//! Acting on what a look reported, and saying what actually happened.
//!
//! `Eyes::act` does a verb to a numbered element of an observation (through
//! buddy_win::act: the very element, re-checked, by UI Automation pattern),
//! then keeps looking until the screen settles and compares before and after.
//! The outcome is decided only from evidence:
//!
//! - Verified: the element's own read-back shows the effect, or the expected
//!   change is on screen.
//! - Happened: a press changed the screen; with no expectation given, Buddy
//!   reports what changed rather than calling it success.
//! - NoEffect: nothing changed within the wait.
//! - Unexpected: something changed, but not what was expected (a dialog, an
//!   error), with what did change.
//! - Interrupted: stopped part-way, with what is on screen now.
//! - Refused: not attempted, with the reason (gone, changed, disabled,
//!   administrator window, password field...).
//!
//! Keyboard actions (`type_text`, `press_keys`) go out only after the window
//! is in front and the focus is verified on the target control.
//!
//! How long to wait for an effect adapts to each app's measured speed.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

pub use crate::gesture::{Gesture, Target, TouchGesture};
use crate::gesture::{ReadBack, Run};
use buddy_core::{Chord, Point, Rect};
use buddy_win::halt::Mark;
use buddy_win::pointer::Step;
use buddy_win::{ActError, Check, Frame, Handle, InputError, Method, Refusal, Verb};
use serde::Serialize;

use crate::{Element, Eyes, Observation, Options};

/// A change the caller expects an action to cause. Text matches ignore case
/// and are whole phrases: "Display is 5" is not found in "Display is 523",
/// "Draft saved" is found in "Draft saved at 10:15".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Expect {
    /// The window in front has this in its title.
    Window(String),
    /// A control or app text with this phrase appears (absent before).
    Appears(String),
    /// A control or app text with this phrase disappears (present before).
    Disappears(String),
    /// The control with this exact name reads exactly `is` (ignoring case
    /// and surrounding spaces): "5" is not met by "52".
    Value { of: String, is: String },
    /// The control with this exact name holds `text` more times than before,
    /// wherever it went in: what typing at the caret does.
    Gains { of: String, text: String },
    /// The control with this exact name changes state (value, checked,
    /// selected, open or enabled), when the new state is not known exactly.
    Changed(String),
    /// The focus moves to a control whose description (role and name, as in
    /// `edit "doc-01"`) has this phrase, and was not there before.
    Focus(String),
}

/// Whether `hay` has `needle` as a whole phrase, ignoring case: where the
/// needle starts or ends with a letter or digit, the text next to the match
/// must not be one.
pub fn has_phrase(hay: &str, needle: &str) -> bool {
    let (hay, needle) = (hay.to_lowercase(), needle.to_lowercase());
    if needle.is_empty() {
        return false;
    }
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let first = word(needle.chars().next());
    let last = word(needle.chars().next_back());
    hay.match_indices(&needle).any(|(i, m)| {
        (!first || !word(hay[..i].chars().next_back()))
            && (!last || !word(hay[i + m.len()..].chars().next()))
    })
}

/// What differs between the look before an action and the look after.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Changes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub appeared: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disappeared: Vec<String>,
    /// Same control, new value or state: `edit "Total": "12" -> "15"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_appeared: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_gone: Vec<String>,
    /// Something was cut or copied (the clipboard changed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipboard: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Changes::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Outcome {
    Verified {
        how: String,
        changes: Changes,
    },
    Happened {
        changes: Changes,
    },
    NoEffect {
        detail: String,
    },
    Unexpected {
        wanted: String,
        changes: Changes,
    },
    /// Stopped part-way (another window came to the front while typing):
    /// part of the input may have gone in; `changes` says what is on screen.
    Interrupted {
        reason: String,
        changes: Changes,
    },
    /// The person told Buddy to stop (the stop hotkey, the spoken stop word,
    /// a stop from the voice model) while this action ran: it ended at its
    /// next check, every held button and key let go. `changes` says what is
    /// on screen; part of the action may have happened.
    Stopped {
        changes: Changes,
    },
    Refused {
        reason: String,
    },
    /// The window runs as administrator and Buddy does not, so Windows
    /// keeps Buddy out of it. Nothing was done. Buddy can work in it only
    /// as its administrator copy (remote.rs), which the person approves.
    NeedsAdmin {
        window: String,
    },
    /// The app stopped responding after the action and had not recovered
    /// when Buddy stopped watching: the action may or may not have taken
    /// effect. Buddy did not repeat it; look again once the app answers.
    /// `changes`: what showed while it still answered.
    StoppedResponding {
        changes: Changes,
    },
}

#[derive(Debug, Serialize, serde::Deserialize)]
pub struct Report {
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<Method>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
    /// The action itself (re-check, pattern call, read-back).
    pub act_ms: f64,
    /// Watching for the effect until the screen settled.
    pub settle_ms: f64,
    /// The last look, for the next step. Taken without OCR.
    #[serde(skip)]
    pub after: Option<Observation>,
}

/// Most entries per list in a change report.
const MAX_LISTED: usize = 12;
/// Between looks while waiting for an effect.
const SETTLE_POLL: Duration = Duration::from_millis(60);
/// A change counts as finished when the screen stays the same this long.
const STABLE_FOR: Duration = Duration::from_millis(250);
/// The shortest and longest wait for a first change, before an action is
/// called NoEffect; between them it follows the app's measured speed.
const QUIET_MIN: Duration = Duration::from_millis(800);
const QUIET_MAX: Duration = Duration::from_millis(4000);
const QUIET_DEFAULT: Duration = Duration::from_millis(1500);
/// Longest wait for the screen to settle once it has started changing.
const SETTLE_MAX: Duration = Duration::from_secs(6);
/// The longest Buddy waits for an app that stopped responding after an
/// action before reporting it so.
const HUNG_MAX: Duration = Duration::from_secs(10);
/// Effect delays remembered per app.
const PACE_SAMPLES: usize = 20;

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0
}

pub(crate) fn label(e: &Element) -> String {
    format!("{} {:?}", e.role.as_str(), e.name)
}

fn state(e: &Element) -> String {
    let mut s = String::new();
    if let Some(v) = &e.value {
        s.push_str(&format!("{v:?}"));
    }
    if let Some(c) = e.checked {
        s.push_str(if c { " checked" } else { " unchecked" });
    }
    if e.selected == Some(true) {
        s.push_str(" selected");
    }
    if let Some(x) = e.expanded {
        s.push_str(if x { " open" } else { " closed" });
    }
    if !e.enabled {
        s.push_str(" disabled");
    }
    s.trim().to_owned()
}

fn capped(mut v: Vec<String>) -> Vec<String> {
    if v.len() > MAX_LISTED {
        let more = v.len() - MAX_LISTED;
        v.truncate(MAX_LISTED);
        v.push(format!("(+{more} more)"));
    }
    v
}

/// Multiset difference: items in `a` not matched by an equal item in `b`.
fn minus(a: &[String], b: &[String]) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for x in b {
        *left.entry(x.as_str()).or_default() += 1;
    }
    a.iter()
        .filter(|x| match left.get_mut(x.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

/// What changed from `before` to `after`.
pub fn changes(before: &Observation, after: &Observation) -> Changes {
    let mut c = Changes {
        clipboard: before.clipboard != after.clipboard,
        ..Changes::default()
    };
    match (&before.window, &after.window) {
        (Some(b), Some(a)) if b.handle != a.handle => {
            // An untitled window says what kind it is (its class and size),
            // so it can be told from an app's real window.
            let kind = if a.title.trim().is_empty() {
                format!(", untitled {} {}x{}", a.class, a.rect.w, a.rect.h)
            } else {
                String::new()
            };
            c.window = Some(format!(
                "now in front: {:?} ({}{kind})",
                a.title,
                a.process.as_deref().unwrap_or("?")
            ));
        }
        (Some(b), Some(a)) if b.title != a.title => {
            c.window = Some(format!("title now {:?}", a.title));
        }
        (None, Some(a)) => c.window = Some(format!("now in front: {:?}", a.title)),
        (Some(_), None) => c.window = Some("no window is in front".into()),
        _ => {}
    }
    let same_window =
        before.window.as_ref().map(|w| w.handle) == after.window.as_ref().map(|w| w.handle);
    // Controls of a window that left the front are not "gone": only compare
    // the controls of one window with the same window.
    if same_window {
        let named = |o: &Observation| -> Vec<String> {
            o.elements
                .iter()
                .filter(|e| !e.name.is_empty())
                .map(label)
                .collect()
        };
        let (b, a) = (named(before), named(after));
        c.appeared = capped(minus(&a, &b));
        c.disappeared = capped(minus(&b, &a));

        // State changes of controls that are unique by role and name.
        let (ib, ia) = (by_label(before), by_label(after));
        let mut changed: Vec<String> = ia
            .iter()
            .filter_map(|(k, a)| {
                let (a, b) = ((*a)?, (*ib.get(k)?)?);
                let (sa, sb) = (state(a), state(b));
                (sa != sb).then(|| format!("{k}: {} -> {}", or_none(&sb), or_none(&sa)))
            })
            .collect();
        changed.sort();
        c.changed = capped(changed);

        let focus = |o: &Observation| o.elements.iter().find(|e| e.focused).map(label);
        let (fb, fa) = (focus(before), focus(after));
        if fb != fa {
            c.focus = Some(fa.map_or("no control has the focus".into(), |f| {
                format!("focus on {f}")
            }));
        }

        let texts = |o: &Observation| -> Vec<String> {
            o.app_texts.iter().map(|t| t.text.clone()).collect()
        };
        let (tb, ta) = (texts(before), texts(after));
        c.text_appeared = capped(minus(&ta, &tb));
        c.text_gone = capped(minus(&tb, &ta));
    }
    c
}

/// Controls by "role name", None where that label is not unique.
fn by_label(o: &Observation) -> HashMap<String, Option<&Element>> {
    let mut m: HashMap<String, Option<&Element>> = HashMap::new();
    for e in &o.elements {
        m.entry(label(e))
            .and_modify(|x| *x = None)
            .or_insert(Some(e));
    }
    m
}

fn or_none(s: &str) -> &str {
    if s.is_empty() { "(nothing)" } else { s }
}

fn mentions(o: &Observation, needle: &str) -> bool {
    o.elements.iter().any(|e| {
        has_phrase(&e.name, needle) || e.value.as_deref().is_some_and(|v| has_phrase(v, needle))
    }) || o.app_texts.iter().any(|t| has_phrase(&t.text, needle))
}

/// Whether `needle` shows in the content itself, not in a field where
/// text is typed (a search box holding "quarterly-plan" doesn't mean a
/// file of that name is in view; seen live).
fn shown_in_content(o: &Observation, needle: &str) -> bool {
    let field =
        |r: buddy_core::Role| matches!(r, buddy_core::Role::Edit | buddy_core::Role::ComboBox);
    let fields: Vec<Rect> = o
        .elements
        .iter()
        .filter(|e| field(e.role))
        .map(|e| e.rect)
        .collect();
    o.elements.iter().filter(|e| !field(e.role)).any(|e| {
        has_phrase(&e.name, needle) || e.value.as_deref().is_some_and(|v| has_phrase(v, needle))
    }) || o
        .app_texts
        .iter()
        .any(|t| has_phrase(&t.text, needle) && !fields.iter().any(|f| f.contains_rect(t.rect)))
}

fn focused(o: &Observation) -> Option<String> {
    o.elements.iter().find(|e| e.focused).map(label)
}

/// Whether `expect` holds in `after` (and, for appear/disappear, not before).
pub fn met(expect: &Expect, before: &Observation, after: &Observation) -> bool {
    match expect {
        Expect::Window(t) => after
            .window
            .as_ref()
            .is_some_and(|w| has_phrase(&w.title, t)),
        // Something appearing is content: text in a field (typed there)
        // doesn't count, and a field holding it before doesn't hide it.
        Expect::Appears(t) => shown_in_content(after, t) && !shown_in_content(before, t),
        Expect::Disappears(t) => mentions(before, t) && !mentions(after, t),
        Expect::Value { of, is } => after.elements.iter().any(|e| {
            e.name == *of
                && e.value
                    .as_deref()
                    .is_some_and(|v| v.trim().to_lowercase() == is.trim().to_lowercase())
        }),
        Expect::Gains { of, text } => {
            let count = |o: &Observation| {
                o.elements
                    .iter()
                    .filter(|e| e.name == *of)
                    .filter_map(|e| e.value.as_deref())
                    .map(|v| v.to_lowercase().matches(&text.to_lowercase()).count())
                    .max()
            };
            !text.is_empty() && matches!((count(before), count(after)), (Some(b), Some(a)) if a > b)
        }
        Expect::Changed(name) => {
            let of = |o: &Observation| {
                o.elements
                    .iter()
                    .filter(|e| e.name == *name)
                    .map(|e| (e.role, state(e)))
                    .collect::<Vec<_>>()
            };
            let (b, a) = (of(before), of(after));
            !b.is_empty() && !a.is_empty() && a != b
        }
        Expect::Focus(t) => {
            focused(after).is_some_and(|f| has_phrase(&f, t))
                && !focused(before).is_some_and(|f| has_phrase(&f, t))
        }
    }
}

fn describe_expect(e: &Expect) -> String {
    match e {
        Expect::Window(t) => format!("a window titled {t:?} in front"),
        Expect::Appears(t) => format!("{t:?} to appear"),
        Expect::Disappears(t) => format!("{t:?} to disappear"),
        Expect::Value { of, is } => format!("{of:?} to read {is:?}"),
        Expect::Gains { of, text } => format!("{of:?} to get {text:?}"),
        Expect::Changed(name) => format!("{name:?} to change"),
        Expect::Focus(t) => format!("the focus on {t:?}"),
    }
}

/// What a look shows, as one number: equal numbers, same screen state.
fn signature(o: &Observation) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    o.window
        .as_ref()
        .map(|w| (w.handle.0, &w.title))
        .hash(&mut h);
    for e in &o.elements {
        (
            e.role, &e.name, &e.value, e.checked, e.selected, e.expanded, e.enabled, e.focused,
        )
            .hash(&mut h);
    }
    for t in &o.app_texts {
        t.text.hash(&mut h);
    }
    h.finish()
}

/// Decides the outcome from the element's read-back, the expectation and
/// what changed. Pure, so every rule is tested.
pub fn judge(
    check: &Check,
    expect: Option<&Expect>,
    expect_met: bool,
    changes: Changes,
) -> Outcome {
    if let Some(x) = expect {
        let wanted = describe_expect(x);
        return if expect_met {
            Outcome::Verified {
                how: wanted,
                changes,
            }
        } else if changes.is_empty() {
            Outcome::NoEffect {
                detail: format!("expected {wanted}; nothing changed"),
            }
        } else {
            Outcome::Unexpected { wanted, changes }
        };
    }
    match check {
        Check::Confirmed(how) => Outcome::Verified {
            how: how.clone(),
            changes,
        },
        Check::NotConfirmed(detail) if changes.is_empty() => Outcome::NoEffect {
            detail: detail.clone(),
        },
        Check::NotConfirmed(detail) => Outcome::Unexpected {
            wanted: format!("the control to change ({detail})"),
            changes,
        },
        Check::NoReadBack | Check::Unclear(_) if changes.is_empty() => Outcome::NoEffect {
            detail: match check {
                Check::Unclear(d) => d.clone(),
                _ => "nothing changed on screen".into(),
            },
        },
        Check::NoReadBack | Check::Unclear(_) => Outcome::Happened { changes },
    }
}

impl Eyes {
    /// How long to wait for a first change in `app` before calling an action
    /// NoEffect: three times its slowest recent effect, within bounds.
    fn quiet_wait(&self, app: &str) -> Duration {
        let pace = self.pace.lock().unwrap_or_else(|p| p.into_inner());
        match pace.get(app) {
            Some(v) if v.len() >= 3 => {
                let slowest = v.iter().max().copied().unwrap_or(QUIET_DEFAULT);
                (slowest * 3).clamp(QUIET_MIN, QUIET_MAX)
            }
            _ => QUIET_DEFAULT,
        }
    }

    fn record_pace(&self, app: &str, d: Duration) {
        let mut pace = self.pace.lock().unwrap_or_else(|p| p.into_inner());
        let v = pace.entry(app.to_owned()).or_default();
        if v.len() >= PACE_SAMPLES {
            v.remove(0);
        }
        v.push(d);
    }

    /// Does `verb` to element `id` of `before`, then watches until the screen
    /// settles and reports what happened. Never retries.
    pub async fn act(
        &self,
        before: &Observation,
        id: u32,
        verb: Verb,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let what = format!("{} {}", verb_name(&verb), target(before, Some(id)));
        logged(
            before,
            &what,
            self.act_inner(before, id, verb, expect, halt).await,
        )
    }

    async fn act_inner(
        &self,
        before: &Observation,
        id: u32,
        verb: Verb,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let (element, tree, app) = match preflight(before, Some(id)) {
            Ok((e, t, a)) => (e.expect("an id was given"), t, a),
            Err(r) => return *r,
        };
        if let Some(r) = hung(before).await {
            return r;
        }
        self.unpark_unless(before, true).await;
        if let Err(r) = wait_for_still_hands(halt).await {
            return *r;
        }
        let Some(tree) = tree else {
            return refused("that look has no readable controls".into());
        };
        let started = Instant::now();
        let since = buddy_win::presence::now();
        // Text goes where the control takes it: a field folded into it, if any.
        let target = match (&verb, element.text_node) {
            (Verb::SetText(_), Some(n)) => n,
            _ => element.node,
        };
        let done = match self.automation.act(tree, target as u32, verb).await {
            Ok(d) => d,
            Err(e) => return refused(reason(e)),
        };
        let act_ms = ms(started.elapsed());
        self.watch(
            before,
            &app,
            (started, since, halt),
            act_ms,
            done.method,
            done.check,
            expect,
        )
        .await
    }

    /// Types `text` with the keyboard into control `target` of `before` (or
    /// into the window when None): only after the window is in front and the
    /// focus is verified on that control. A control with a name and a value
    /// is expected to read the text afterwards unless `expect` says otherwise.
    pub async fn type_text(
        &self,
        before: &Observation,
        target: Option<u32>,
        text: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        // The text itself is never logged: it may be private.
        let what = format!(
            "type {} characters into {}",
            text.chars().count(),
            self::target(before, target)
        );
        logged(
            before,
            &what,
            self.type_inner(before, target, text, expect, halt).await,
        )
    }

    async fn type_inner(
        &self,
        before: &Observation,
        target: Option<u32>,
        text: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let (element, _, app) = match preflight(before, target) {
            Ok(x) => x,
            Err(r) => return *r,
        };
        if let Some(r) = hung(before).await {
            return r;
        }
        if element.is_some_and(|e| e.password) {
            return refused(Refusal::Password.to_string());
        }
        let expect = expect.or_else(|| {
            let e = element?;
            let simple = !text.contains(['\n', '\t']);
            (e.actions.value && !e.name.is_empty() && simple).then(|| Expect::Gains {
                of: e.name.clone(),
                text: text.to_owned(),
            })
        });
        let text = text.to_owned();
        self.keys(
            before,
            element,
            &app,
            expect,
            Method::Keyboard,
            halt,
            move |w, h| buddy_win::input::type_text(w, &text, h),
        )
        .await
    }

    /// Presses a key or shortcut ("Enter", "F2", "Ctrl+S") with control
    /// `target` focused (or in the window when None), after the same checks
    /// as typing.
    pub async fn press_keys(
        &self,
        before: &Observation,
        target: Option<u32>,
        keys: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let what = format!("press {keys} in {}", self::target(before, target));
        logged(
            before,
            &what,
            self.press_inner(before, target, keys, expect, halt).await,
        )
    }

    async fn press_inner(
        &self,
        before: &Observation,
        target: Option<u32>,
        keys: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        // One chord ("ctrl+s") or several in turn ("2 4 0", "ctrl+a delete").
        // A single character with no key of its own ("*", "%") is typed as
        // that character, as a person types it.
        let mut chords: Vec<Result<Chord, String>> = Vec::new();
        for k in key_sequence(keys) {
            match Chord::press(&k) {
                Ok(c) => chords.push(Ok(c)),
                Err(_) if k.chars().count() == 1 => chords.push(Err(k)),
                Err(e) => return refused(format!("{k:?} is not a key Buddy can press: {e}")),
            }
        }
        if chords.is_empty() || chords.len() > MAX_CHORDS {
            return refused(format!(
                "give 1 to {MAX_CHORDS} keys to press, not {}",
                chords.len()
            ));
        }
        let (element, _, app) = match preflight(before, target) {
            Ok(x) => x,
            Err(r) => return *r,
        };
        if let Some(r) = hung(before).await {
            return r;
        }
        self.keys(
            before,
            element,
            &app,
            expect,
            Method::Keyboard,
            halt,
            move |w, h| {
                for c in &chords {
                    match c {
                        Ok(c) => buddy_win::input::press(w, *c, h)?,
                        Err(ch) => buddy_win::input::type_text(w, ch, h)?,
                    }
                }
                Ok(())
            },
        )
        .await
    }

    /// Clicks the middle of control `id` with the left button. For controls
    /// that offer no UI Automation action: prefer `act`.
    pub async fn click(
        &self,
        before: &Observation,
        id: u32,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        self.pointer(before, Gesture::click(Target::Element(id)), expect, halt)
            .await
    }

    /// Clicks a spot of the window `before` shows, for what is drawn but
    /// not a control (a canvas, a character grid, a game).
    pub async fn click_at(
        &self,
        before: &Observation,
        at: Point,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        self.pointer(before, Gesture::click(Target::Point(at)), expect, halt)
            .await
    }

    /// Does a pointer or touch gesture with the person's cursor, borrowed
    /// for the gesture and put back (pointer.rs, touch.rs). Without an
    /// expectation, the gesture is verified by the screen changing where it
    /// happened (drawn content has no control to read back).
    pub async fn pointer(
        &self,
        before: &Observation,
        gesture: Gesture,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let what = gesture.describe(before);
        logged(
            before,
            &what,
            self.pointer_inner(before, gesture, expect, halt).await,
        )
    }

    async fn pointer_inner(
        &self,
        before: &Observation,
        gesture: Gesture,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Report {
        let app = match preflight(before, None) {
            Ok((_, _, a)) => a,
            Err(r) => return *r,
        };
        if let Some(r) = hung(before).await {
            return r;
        }
        let plan = match gesture.plan(before) {
            Ok(p) => p,
            Err(r) => return refused(r),
        };
        if let Run::Mouse { also, .. } = &plan.run
            && also
                .iter()
                .any(|h| self.is_private(&buddy_win::window_info(*h)))
        {
            return refused(
                "the other window is private (a password manager or one you listed): Buddy \
                 does not act in it"
                    .into(),
            );
        }
        let open = expect.is_none();
        let marks = plan.marks.clone();
        let plan_back = plan.read_back.clone();
        let mut r = match plan.run {
            Run::Mouse { steps, also, keep } => {
                let parked = self.parked.clone();
                self.keys(
                    before,
                    None,
                    &app,
                    expect,
                    Method::Pointer,
                    halt,
                    move |w, h| mouse(&parked, w, &also, &steps, keep, h),
                )
                .await
            }
            Run::Touch { frames } => {
                self.release_pointer().await;
                self.keys(
                    before,
                    None,
                    &app,
                    expect,
                    Method::Touch,
                    halt,
                    move |w, h| buddy_win::touch::gesture(w, &[], &frames, h),
                )
                .await
            }
        };
        // Without an expectation, read the gesture's own effect back: the
        // control pressed on changed state, the content moved under the
        // wheel, or the screen changed where Buddy acted (drawn content has
        // no control to read back, so Buddy looks, as a person does).
        if open
            && matches!(
                r.outcome,
                Outcome::Happened { .. } | Outcome::NoEffect { .. }
            )
        {
            let how = r.after.as_ref().and_then(|a| {
                read_back(&plan_back, before, a).or_else(|| {
                    marks
                        .iter()
                        .any(|&(at, half)| region_changed(&before.frame, &a.frame, at, half))
                        .then(|| "the screen changed where Buddy acted".to_owned())
                })
            });
            if let Some(how) = how {
                let changes = match std::mem::replace(
                    &mut r.outcome,
                    Outcome::NoEffect {
                        detail: String::new(),
                    },
                ) {
                    Outcome::Happened { changes } => changes,
                    _ => Changes::default(),
                };
                r.check = Some(Check::Confirmed(how.clone()));
                r.outcome = Outcome::Verified { how, changes };
            }
        }
        r
    }

    /// Keeps a parked pointer only for what may use it: a pointer gesture or
    /// a UI Automation action in the same window (a menu item a hover
    /// opened). Typing, keys and touch, or another window, put it back.
    async fn unpark_unless(&self, before: &Observation, may_use: bool) {
        let window = before.window.as_ref().map(|w| w.handle);
        let keep = self
            .parked
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|l| Some(l.window()) == window && may_use);
        if !keep {
            self.release_pointer().await;
        }
    }

    /// Turns the wheel at `at`, one notch at a time, looking after each,
    /// until a control or text with `phrase` is in view (Verified), the
    /// content stops moving (the end: NoEffect), or `max` notches.
    /// `down`: toward the end of the content.
    pub async fn wheel_until(
        &self,
        before: &Observation,
        at: Target,
        down: bool,
        phrase: &str,
        max: u32,
        halt: Mark,
    ) -> Report {
        if shown_in_content(before, phrase) {
            return Report {
                outcome: Outcome::Verified {
                    how: format!("\"{phrase}\" is already in view"),
                    changes: Changes::default(),
                },
                method: None,
                check: None,
                act_ms: 0.0,
                settle_ms: 0.0,
                after: None,
            };
        }
        // Control numbers change from look to look: the wheel stays at one
        // screen point, over the content being scrolled.
        let point = match at.resolve(before) {
            Ok((p, _)) => p,
            Err(r) => return refused(r),
        };
        let mut last: Option<Observation> = None;
        let (mut act_ms, mut settle_ms) = (0.0, 0.0);
        for n in 1..=max.max(1) {
            let now = last.as_ref().unwrap_or(before);
            if halt.stopped() {
                return stopped(changes(before, now), act_ms, settle_ms, last);
            }
            let gesture = Gesture::Wheel {
                at: Target::Point(point),
                down: if down { 1 } else { -1 },
                right: 0,
                keys: buddy_core::Modifiers::NONE,
            };
            let what = gesture.describe(now);
            let mut r = logged(
                now,
                &what,
                self.pointer_inner(now, gesture, Some(Expect::Appears(phrase.to_owned())), halt)
                    .await,
            );
            act_ms += r.act_ms;
            settle_ms += r.settle_ms;
            r.act_ms = act_ms;
            r.settle_ms = settle_ms;
            match &r.outcome {
                Outcome::Verified { changes, .. } => {
                    r.outcome = Outcome::Verified {
                        how: format!("\"{phrase}\" came into view after {n} notches"),
                        changes: changes.clone(),
                    };
                    return r;
                }
                Outcome::Interrupted { .. } | Outcome::Stopped { .. } | Outcome::Refused { .. } => {
                    return r;
                }
                _ => {}
            }
            let Some(after) = r.after.take() else {
                return r;
            };
            // Nothing moved: the content is at its end.
            if signature(&after) == signature(now) {
                r.outcome = Outcome::NoEffect {
                    detail: format!(
                        "the content stopped moving after {n} notches; \"{phrase}\" is not there"
                    ),
                };
                r.after = Some(after);
                return r;
            }
            last = Some(after);
        }
        Report {
            outcome: Outcome::NoEffect {
                detail: format!("\"{phrase}\" did not come into view in {max} notches"),
            },
            method: Some(Method::Pointer),
            check: None,
            act_ms,
            settle_ms,
            after: last,
        }
    }

    /// Puts the person's cursor back if a hover left it parked (see
    /// `mouse`). Call when a task is done; Buddy also does it before typing,
    /// before a touch gesture and before working in another window.
    pub async fn release_pointer(&self) {
        let parked = self.parked.lock().unwrap().take();
        if let Some(lease) = parked {
            let _ = tokio::task::spawn_blocking(move || lease.end()).await;
        }
    }

    /// The report for input that stopped part-way: what is on screen now.
    async fn interrupted(
        &self,
        before: &Observation,
        e: InputError,
        method: Method,
        act_ms: f64,
    ) -> Report {
        let after = self.look(no_ocr()).await.ok();
        let changes = after
            .as_ref()
            .map(|a| changes(before, a))
            .unwrap_or_default();
        let outcome = match e {
            InputError::Stopped | InputError::StoppedTyping { .. } => Outcome::Stopped { changes },
            e => Outcome::Interrupted {
                reason: e.to_string(),
                changes,
            },
        };
        Report {
            outcome,
            method: Some(method),
            check: None,
            act_ms,
            settle_ms: 0.0,
            after,
        }
    }

    /// The input path shared by typing, key presses and clicks.
    #[allow(clippy::too_many_arguments)]
    async fn keys(
        &self,
        before: &Observation,
        element: Option<&Element>,
        app: &str,
        expect: Option<Expect>,
        method: Method,
        halt: Mark,
        send: impl FnOnce(Handle, Mark) -> Result<(), InputError> + Send + 'static,
    ) -> Report {
        let Some(window) = before.window.as_ref().map(|w| w.handle) else {
            return refused("no window is in front to type into".into());
        };
        self.unpark_unless(before, method == Method::Pointer).await;
        if let Err(r) = wait_for_still_hands(halt).await {
            return *r;
        }
        let started = Instant::now();
        let since = buddy_win::presence::now();
        if let Err(e) = self.automation.bring_to_front(window).await {
            return refused(reason(e));
        }
        if let Some(e) = element {
            let Some(tree) = before.tree else {
                return refused("that look has no readable controls".into());
            };
            match self.automation.act(tree, e.node as u32, Verb::Focus).await {
                Ok(d) if matches!(d.check, Check::Confirmed(_)) => {}
                Ok(_) => return refused(Refusal::FocusElsewhere.to_string()),
                Err(e) => return refused(reason(e)),
            }
        }
        let sent = tokio::task::spawn_blocking(move || send(window, halt)).await;
        let act_ms = ms(started.elapsed());
        match sent {
            Ok(Ok(())) => {}
            // Part of the input may have gone in: say what is on screen now.
            Ok(Err(e)) => return self.interrupted(before, e, method, act_ms).await,
            Err(_) => return refused("the keyboard input failed unexpectedly".into()),
        }
        self.watch(
            before,
            app,
            (started, since, halt),
            act_ms,
            method,
            Check::NoReadBack,
            expect,
        )
        .await
    }

    /// Watches the screen after an action until it settles, then judges.
    /// `started` is when the action began, also as a system tick: if the
    /// person used the mouse or keyboard since, what changed may be theirs,
    /// so the outcome is uncertain and never reported as Buddy's success.
    #[allow(clippy::too_many_arguments)]
    async fn watch(
        &self,
        before: &Observation,
        app: &str,
        (started, since, halt): (Instant, u64, Mark),
        act_ms: f64,
        method: Method,
        check: Check,
        expect: Option<Expect>,
    ) -> Report {
        let quiet = self.quiet_wait(app);
        let watch = Instant::now();
        let before_sig = signature(before);
        let mut first_change: Option<Duration> = None;
        let mut last_sig = before_sig;
        let mut stable_since = Instant::now();
        let mut after: Option<Observation> = None;
        // A look at a busy or hung app has no controls: it says nothing about
        // the action, so it is no change and no settling. Buddy waits for the
        // app, then gives it a fresh quiet wait once it answers again.
        let mut hung_look: Option<Observation> = None;
        let mut quiet_from = Instant::now();
        loop {
            let Ok(now) = self.look(no_ocr()).await else {
                break;
            };
            if halt.stopped() {
                // Told to stop: no more waiting; report what is on screen.
                after = Some(now);
                break;
            }
            if now.not_responding {
                hung_look = Some(now);
                quiet_from = Instant::now();
                if watch.elapsed() >= HUNG_MAX {
                    break;
                }
                tokio::time::sleep(SETTLE_POLL).await;
                continue;
            }
            hung_look = None;
            let sig = signature(&now);
            if sig != last_sig {
                last_sig = sig;
                stable_since = Instant::now();
            }
            if first_change.is_none() && sig != before_sig {
                first_change = Some(started.elapsed());
            }
            let hit = expect.as_ref().is_some_and(|x| met(x, before, &now));
            after = Some(now);
            let elapsed = watch.elapsed();
            let settled = first_change.is_some() && stable_since.elapsed() >= STABLE_FOR;
            if hit
                || settled
                || (first_change.is_none() && quiet_from.elapsed() >= quiet)
                || elapsed >= SETTLE_MAX
            {
                break;
            }
            tokio::time::sleep(SETTLE_POLL).await;
        }
        let settle_ms = ms(watch.elapsed());
        if let Some(d) = first_change {
            self.record_pace(app, d);
        }
        let (changes, expect_met) = match &after {
            Some(a) => (
                changes(before, a),
                expect.as_ref().is_some_and(|x| met(x, before, a)),
            ),
            None => (Changes::default(), false),
        };
        // Still hung decides first: whoever else used the PC, the action's
        // effect can't be known until the app answers.
        let outcome = if halt.stopped() {
            Outcome::Stopped { changes }
        } else if hung_look.is_some() && !expect_met {
            Outcome::StoppedResponding { changes }
        } else if buddy_win::presence::active_since(since) {
            Outcome::Interrupted {
                reason: "you used the mouse or keyboard while Buddy acted, so what changed may be \
                         yours; Buddy is not counting it as done"
                    .into(),
                changes,
            }
        } else {
            judge(&check, expect.as_ref(), expect_met, changes)
        };
        Report {
            outcome,
            method: Some(method),
            check: Some(check),
            act_ms,
            settle_ms,
            // Still hung: the last look shows that (with its picture).
            after: hung_look.or(after),
        }
    }
}

/// Half the side of the box around a click that is compared.
const SPOT: i32 = 24;
/// Pixels that must differ in that box: a whole highlight or mark, more than
/// a blinking text caret (1-2 px by ~16 px) can make.
const SPOT_PIXELS: usize = 64;
/// How much a channel must differ to count (out of 255): above capture noise.
const SPOT_DELTA: u8 = 40;

/// What a gesture's own effect reads back as, if it shows: the control
/// pressed on changed state, or the content moved the way the wheel turned.
fn read_back(how: &ReadBack, before: &Observation, after: &Observation) -> Option<String> {
    match how {
        ReadBack::None => None,
        ReadBack::Control(e) => {
            // The same control, found by its label when that is unique.
            let key = label(e);
            let was = by_label(before).get(&key).copied().flatten().map(state)?;
            let now = by_label(after).get(&key).copied().flatten().map(state)?;
            (was != now).then(|| format!("{key} changed: {} -> {}", or_none(&was), or_none(&now)))
        }
        ReadBack::Scroll { down, right } => scrolled(before, after, *down, *right),
    }
}

/// Whether the content moved as the wheel turned: controls in both looks
/// moved together, the opposite way to the wheel (wheel down, content up),
/// by one shared distance. Only controls that kept their size count:
/// scrolled content keeps its size, while a scroll bar's page buttons grow
/// and shrink and an item cut by the edge of the view changes height.
/// A change elsewhere cannot look like that.
pub(crate) fn scrolled(
    before: &Observation,
    after: &Observation,
    down: i32,
    right: i32,
) -> Option<String> {
    let (b, a) = (by_label(before), by_label(after));
    let mut moves: Vec<(i32, i32)> = Vec::new();
    for (k, e) in &b {
        if let (Some(e), Some(Some(n))) = (e, a.get(k)) {
            if (e.rect.w, e.rect.h) != (n.rect.w, n.rect.h) {
                continue;
            }
            let d = (n.rect.x - e.rect.x, n.rect.y - e.rect.y);
            if d.0.abs() >= 2 || d.1.abs() >= 2 {
                moves.push(d);
            }
        }
    }
    let want = |d: (i32, i32)| {
        (down == 0 || d.1.signum() == -down.signum())
            && (right == 0 || d.0.signum() == -right.signum())
    };
    let agree: Vec<&(i32, i32)> = moves.iter().filter(|&&d| want(d)).collect();
    // Most moved controls share one distance (within 2 px).
    let (best, count) = agree
        .iter()
        .map(|&&d| {
            let n = agree
                .iter()
                .filter(|&&&o| (o.0 - d.0).abs() <= 2 && (o.1 - d.1).abs() <= 2)
                .count();
            (d, n)
        })
        .max_by_key(|&(_, n)| n)?;
    if count < 2 || count * 5 < moves.len() * 4 {
        return None;
    }
    let way = match (best.0.signum(), best.1.signum()) {
        (_, -1) => format!("up {} px", -best.1),
        (_, 1) => format!("down {} px", best.1),
        (-1, _) => format!("left {} px", -best.0),
        _ => format!("right {} px", best.0),
    };
    Some(format!(
        "the content moved {way} under the wheel ({count} controls)"
    ))
}

/// The lease a hover left open, if any.
pub(crate) type Parked = std::sync::Arc<std::sync::Mutex<Option<buddy_win::pointer::Lease>>>;

/// Runs mouse `steps` in `window`, continuing a parked lease there (so a
/// menu a hover opened stays open: the pointer does not go back between),
/// or a new one. `keep` parks the lease afterwards instead of ending it:
/// the pointer stays where it rests until the next gesture, the end of the
/// task, or the person taking the mouse (then it is theirs, and stays).
fn mouse(
    parked: &Parked,
    window: Handle,
    also: &[Handle],
    steps: &[Step],
    keep: bool,
    halt: Mark,
) -> Result<(), InputError> {
    let old = parked.lock().unwrap().take();
    let mut lease = match old {
        Some(mut l) if l.window() == window && !l.person_moved() => {
            l.rearm(halt);
            l
        }
        other => {
            if let Some(l) = other {
                let _ = l.end();
            }
            buddy_win::pointer::Lease::begin(window, also, halt)?
        }
    };
    lease.allow(also);
    let ran = lease.run(steps);
    if keep && ran.is_ok() {
        *parked.lock().unwrap() = Some(lease);
        return Ok(());
    }
    ran.and(lease.end())
}

/// Whether the screen changed visibly around `at` between two frames.
pub fn spot_changed(before: &Frame, after: &Frame, at: Point) -> bool {
    region_changed(before, after, at, SPOT)
}

/// Whether the screen changed visibly in the box `half` pixels around `at`.
pub fn region_changed(before: &Frame, after: &Frame, at: Point, half: i32) -> bool {
    if before.origin != after.origin || before.width != after.width || before.height != after.height
    {
        return false;
    }
    let (x0, y0) = (at.x - before.origin.x, at.y - before.origin.y);
    let (w, h) = (before.width as i32, before.height as i32);
    let mut changed = 0;
    for y in (y0 - half).max(0)..(y0 + half).min(h) {
        for x in (x0 - half).max(0)..(x0 + half).min(w) {
            let i = ((y * w + x) * 4) as usize;
            let differs =
                (0..3).any(|c| before.bgra[i + c].abs_diff(after.bgra[i + c]) > SPOT_DELTA);
            if differs {
                changed += 1;
                if changed >= SPOT_PIXELS {
                    return true;
                }
            }
        }
    }
    false
}

/// Most chords one `keys` action presses in turn.
const MAX_CHORDS: usize = 24;

/// The chords in a key sequence: separated by spaces, with "ctrl + s"
/// read as one chord.
pub fn key_sequence(keys: &str) -> Vec<String> {
    let mut joined = String::new();
    for part in keys.split('+') {
        if !joined.is_empty() {
            joined.push('+');
        }
        joined.push_str(if joined.is_empty() {
            part.trim_end()
        } else {
            part.trim()
        });
    }
    joined.split_whitespace().map(str::to_owned).collect()
}

/// The person's hands must have been still this long before Buddy acts.
const STILL_FOR: Duration = Duration::from_millis(300);
/// Longest Buddy waits for that before saying so instead of acting.
const STILL_WAIT: Duration = Duration::from_secs(5);

/// Waits until the person has not touched the mouse or keyboard for
/// `STILL_FOR`: Buddy never acts under their hands. Err: the report for not
/// acting (refused, or stopped while waiting).
async fn wait_for_still_hands(halt: Mark) -> Result<(), Box<Report>> {
    use buddy_win::presence;
    presence::start().map_err(|e| {
        Box::new(refused(format!(
            "Buddy can't watch for your input, so it won't act: {e}"
        )))
    })?;
    let until = Instant::now() + STILL_WAIT;
    loop {
        // Checked first: a stop before anything was sent ends the action.
        if halt.stopped() {
            return Err(Box::new(stopped(Changes::default(), 0.0, 0.0, None)));
        }
        if presence::idle() >= STILL_FOR {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(Box::new(refused(format!(
                "you have been using the mouse or keyboard; Buddy waited {} s and did not act",
                STILL_WAIT.as_secs()
            ))));
        }
        tokio::time::sleep(
            STILL_FOR
                .saturating_sub(presence::idle())
                .clamp(Duration::from_millis(5), Duration::from_millis(20)),
        )
        .await;
    }
}

/// What an action is done to, for the log: the control, or the window.
fn target(before: &Observation, id: Option<u32>) -> String {
    match id.and_then(|id| before.elements.iter().find(|e| e.id == id)) {
        Some(e) => format!("[{}] {}", e.id, label(e)),
        None if id.is_some() => format!("[{}] (not in the look)", id.unwrap_or_default()),
        None => "the window".into(),
    }
}

/// A verb for the log, without the text it carries.
fn verb_name(v: &Verb) -> String {
    match v {
        Verb::SetText(t) => format!("set text ({} characters)", t.chars().count()),
        v => format!("{v:?}").to_lowercase(),
    }
}

/// Logs one action's outcome (every action Buddy does or refuses) and
/// passes the report on.
fn logged(before: &Observation, what: &str, r: Report) -> Report {
    let app = before
        .window
        .as_ref()
        .and_then(|w| w.process.as_deref())
        .unwrap_or("?");
    let (kind, why) = match &r.outcome {
        Outcome::Verified { how, .. } => ("verified", how.as_str()),
        Outcome::Happened { .. } => ("happened", ""),
        Outcome::NoEffect { detail } => ("no effect", detail.as_str()),
        Outcome::Unexpected { wanted, .. } => ("unexpected", wanted.as_str()),
        Outcome::Interrupted { reason, .. } => ("interrupted", reason.as_str()),
        Outcome::Stopped { .. } => ("stopped", "you told Buddy to stop"),
        Outcome::Refused { reason } => ("refused", reason.as_str()),
        Outcome::NeedsAdmin { window } => ("needs administrator", window.as_str()),
        Outcome::StoppedResponding { .. } => ("stopped responding", ""),
    };
    tracing::info!(
        target: "buddy::hands",
        app,
        action = what,
        outcome = kind,
        why,
        method = ?r.method,
        act_ms = r.act_ms,
        settle_ms = r.settle_ms,
        "action"
    );
    r
}

fn no_ocr() -> Options {
    Options {
        ocr: false,
        ..Options::default()
    }
}

/// The report for an action a stop ended before or between its steps.
pub(crate) fn stopped(
    changes: Changes,
    act_ms: f64,
    settle_ms: f64,
    after: Option<Observation>,
) -> Report {
    Report {
        outcome: Outcome::Stopped { changes },
        method: None,
        check: None,
        act_ms,
        settle_ms,
        after,
    }
}

fn refused(reason: String) -> Report {
    Report {
        outcome: Outcome::Refused { reason },
        method: None,
        check: None,
        act_ms: 0.0,
        settle_ms: 0.0,
        after: None,
    }
}

fn reason(e: ActError) -> String {
    match e {
        ActError::Refused(r) => r.to_string(),
        e => e.to_string(),
    }
}

/// What an action may go on with: the element, the snapshot, the app.
type Cleared<'a> = (Option<&'a Element>, Option<u64>, String);

/// How long a window may take to answer before Buddy calls it hung. A
/// healthy app answers in well under a millisecond.
const ANSWER_WITHIN: Duration = Duration::from_millis(500);

/// Refuses an action on a window that is not answering: input sent now
/// would wait in its queue and land whenever it wakes, out of Buddy's sight.
async fn hung(before: &Observation) -> Option<Report> {
    let w = before.window.as_ref()?;
    let (handle, title) = (w.handle, w.title.clone());
    let answers = tokio::task::spawn_blocking(move || buddy_win::responds(handle, ANSWER_WITHIN))
        .await
        .unwrap_or(true);
    (!answers).then(|| {
        refused(format!(
            "{title:?} is not responding; Buddy did nothing, because input sent now would \
             reach it whenever it wakes. Look again once it answers"
        ))
    })
}

/// Whether Buddy itself runs as administrator (its copy for such windows).
static SELF_ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Checks that hold for every action: the element exists in the look and the
/// window is not an administrator's. Returns the element, the snapshot and
/// the app's process name.
fn preflight(before: &Observation, id: Option<u32>) -> Result<Cleared<'_>, Box<Report>> {
    if before.private {
        return Err(Box::new(refused(
            "the window is private (a password manager or one you listed): Buddy does not act \
             in it"
                .into(),
        )));
    }
    // Next: an administrator's window shows Buddy no controls, so any
    // other reason would hide the real one. Buddy's administrator copy
    // may act in it.
    if let Some(w) = &before.window
        && w.elevated == Some(true)
        && !*SELF_ELEVATED.get_or_init(buddy_win::elevate::is_elevated)
    {
        return Err(Box::new(Report {
            outcome: Outcome::NeedsAdmin {
                window: w.title.clone(),
            },
            ..refused(String::new())
        }));
    }
    let element = match id {
        Some(id) => Some(before.elements.iter().find(|e| e.id == id).ok_or_else(|| {
            Box::new(refused(format!("there is no control [{id}] in that look")))
        })?),
        None => None,
    };
    let app = before
        .window
        .as_ref()
        .and_then(|w| w.process.clone())
        .unwrap_or_default();
    Ok((element, before.tree, app))
}

#[cfg(test)]
pub(crate) mod tests {

    #[test]
    fn a_cut_or_copy_is_a_change_though_the_screen_is_the_same() {
        let before = obs(1, "W", vec![], &["a"]);
        let mut after = obs(1, "W", vec![], &["a"]);
        assert!(changes(&before, &after).is_empty());
        after.clipboard = before.clipboard + 1;
        let c = changes(&before, &after);
        assert!(c.clipboard && !c.is_empty());
    }

    #[test]
    fn a_key_sequence_splits_on_spaces_but_keeps_chords_whole() {
        assert_eq!(super::key_sequence("2 4 0"), vec!["2", "4", "0"]);
        assert_eq!(super::key_sequence("ctrl + s"), vec!["ctrl+s"]);
        assert_eq!(
            super::key_sequence("ctrl+a delete"),
            vec!["ctrl+a", "delete"]
        );
        assert_eq!(super::key_sequence(" enter "), vec!["enter"]);
    }
    use super::*;
    use crate::{OcrScope, TextItem, Timings};
    use buddy_core::{Point, Rect, Role};
    use buddy_win::{Actions, Frame, Handle, Monitor, WindowInfo};

    #[test]
    fn text_typed_into_a_field_is_not_content_in_view() {
        let search = el(1, Role::Edit, "Search bench-files", Some("quarterly-plan"));
        let o = obs(1, "Search Results", vec![search.clone()], &[]);
        assert!(!shown_in_content(&o, "quarterly-plan"));
        let file = el(2, Role::ListItem, "quarterly-plan", None);
        let o = obs(1, "Search Results", vec![search, file], &[]);
        assert!(shown_in_content(&o, "quarterly-plan"));
        // So a match scrolling into view still counts while the box holds it.
        let before = obs(1, "x", vec![el(1, Role::Edit, "Search", Some("plan"))], &[]);
        let after = obs(
            1,
            "x",
            vec![
                el(1, Role::Edit, "Search", Some("plan")),
                el(2, Role::ListItem, "plan", None),
            ],
            &[],
        );
        assert!(met(&Expect::Appears("plan".into()), &before, &after));
        assert!(!met(&Expect::Appears("plan".into()), &before, &before));
    }

    pub(crate) fn el(id: u32, role: Role, name: &str, value: Option<&str>) -> Element {
        Element {
            id,
            role,
            name: name.into(),
            rect: Rect::new(10 * id as i32, 10, 8, 8),
            enabled: true,
            focused: false,
            password: false,
            actions: Actions::default(),
            value: value.map(Into::into),
            checked: None,
            selected: None,
            expanded: None,
            dialog: None,
            details: Vec::new(),
            text_node: None,
            named_by_layout: false,
            node: id as usize,
        }
    }

    pub(crate) fn obs(
        window: isize,
        title: &str,
        elements: Vec<Element>,
        texts: &[&str],
    ) -> Observation {
        Observation {
            monitor: Monitor {
                handle: Handle(1),
                device: "D".into(),
                rect: Rect::new(0, 0, 1366, 768),
                work: Rect::new(0, 0, 1366, 720),
                dpi: 96,
                primary: true,
            },
            window: Some(WindowInfo {
                handle: Handle(window),
                title: title.into(),
                class: "C".into(),
                pid: 1,
                process: Some("app.exe".into()),
                rect: Rect::new(0, 0, 800, 600),
                monitor: Handle(1),
                minimized: false,
                visible: true,
                cloaked: false,
                elevated: Some(false),
            }),
            frame: Frame {
                width: 0,
                height: 0,
                bgra: Vec::new(),
                origin: Point { x: 0, y: 0 },
                captured_at: Instant::now(),
            },
            elements,
            elements_truncated: false,
            app_texts: texts
                .iter()
                .map(|t| TextItem {
                    text: (*t).into(),
                    rect: Rect::new(0, 0, 10, 10),
                })
                .collect(),
            ocr_texts: Vec::new(),
            ocr_scope: OcrScope::ActiveWindow,
            timings: Timings::default(),
            warnings: Vec::new(),
            not_responding: false,
            private: false,
            clipboard: 0,
            tree: Some(1),
            remote: None,
        }
    }

    fn some_change() -> Changes {
        Changes {
            appeared: vec!["button \"OK\"".into()],
            ..Changes::default()
        }
    }

    #[test]
    fn a_spot_changes_only_with_a_real_mark_not_a_caret() {
        let frame = |paint: &dyn Fn(i32, i32) -> bool| {
            let (w, h) = (200u32, 100u32);
            let mut bgra = vec![255u8; (w * h * 4) as usize];
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    if paint(x, y) {
                        let i = ((y * w as i32 + x) * 4) as usize;
                        bgra[i..i + 3].copy_from_slice(&[40, 90, 200]);
                    }
                }
            }
            Frame {
                width: w,
                height: h,
                bgra,
                origin: Point { x: 100, y: 50 },
                captured_at: std::time::Instant::now(),
            }
        };
        let plain = frame(&|_, _| false);
        let at = Point { x: 150, y: 100 }; // pixel (50, 50)
        // A highlighted cell under the click: changed.
        let cell = frame(&|x, y| (40..60).contains(&x) && (40..60).contains(&y));
        assert!(spot_changed(&plain, &cell, at));
        // A caret, 2 px by 16 px, next to it: not enough.
        let caret = frame(&|x, y| (55..57).contains(&x) && (42..58).contains(&y));
        assert!(!spot_changed(&plain, &caret, at));
        // A change far from the click: not this spot.
        let far = frame(&|x, y| (150..190).contains(&x) && (10..50).contains(&y));
        assert!(!spot_changed(&plain, &far, at));
        assert!(!spot_changed(&plain, &plain, at));
    }

    #[test]
    fn phrases_match_whole_words_only() {
        assert!(has_phrase("Display is 5", "display is 5"));
        assert!(!has_phrase("Display is 523", "Display is 5"));
        assert!(!has_phrase("Display is 52", "Display is 5"));
        assert!(has_phrase("Draft saved at 10:15", "Draft saved"));
        assert!(has_phrase("beta-renamed.csv", "beta-renamed"));
        assert!(!has_phrase("n0=12", "n0=1"));
        assert!(has_phrase("alpha 0 k9", " k9"));
        assert!(has_phrase("Page two - Brave", "Page two"));
        assert!(!has_phrase("anything", ""));
    }

    #[test]
    fn changed_and_focus_expectations() {
        let make = |checked: bool, editing: bool| {
            let mut express = el(1, Role::CheckBox, "Express", None);
            express.checked = Some(checked);
            let mut row = el(2, Role::ListItem, "doc-01", None);
            row.focused = !editing;
            let mut elements = vec![express, row];
            if editing {
                let mut edit = el(3, Role::Edit, "doc-01", Some("doc-01"));
                edit.focused = true;
                elements.push(edit);
            }
            obs(1, "Form", elements, &[])
        };
        let before = make(false, false);
        let after = make(true, true);
        assert!(met(&Expect::Changed("Express".into()), &before, &after));
        assert!(!met(
            &Expect::Changed("Express".into()),
            &before,
            &make(false, false)
        ));
        assert!(!met(&Expect::Changed("Missing".into()), &before, &after));
        assert!(met(
            &Expect::Focus("edit \"doc-01\"".into()),
            &before,
            &after
        ));
        // Already focused before (the row): not a move of the focus.
        assert!(!met(&Expect::Focus("doc-01".into()), &before, &after));
    }

    #[test]
    fn a_confirmed_read_back_is_verified() {
        let o = judge(
            &Check::Confirmed("now on".into()),
            None,
            false,
            Changes::default(),
        );
        assert!(matches!(o, Outcome::Verified { how, .. } if how == "now on"));
    }

    #[test]
    fn a_press_with_no_change_is_no_effect_and_with_change_only_happened() {
        assert!(matches!(
            judge(&Check::NoReadBack, None, false, Changes::default()),
            Outcome::NoEffect { .. }
        ));
        // Without an expectation, a change is reported, never called success.
        assert!(matches!(
            judge(&Check::NoReadBack, None, false, some_change()),
            Outcome::Happened { .. }
        ));
    }

    #[test]
    fn a_read_back_that_failed_is_no_effect_or_unexpected() {
        let c = Check::NotConfirmed("still off".into());
        assert!(matches!(
            judge(&c, None, false, Changes::default()),
            Outcome::NoEffect { .. }
        ));
        assert!(matches!(
            judge(&c, None, false, some_change()),
            Outcome::Unexpected { .. }
        ));
    }

    #[test]
    fn an_expectation_decides_over_the_read_back() {
        let x = Expect::Window("Save As".into());
        let ok = Check::Confirmed("now on".into());
        assert!(matches!(
            judge(&ok, Some(&x), true, some_change()),
            Outcome::Verified { .. }
        ));
        assert!(matches!(
            judge(&ok, Some(&x), false, some_change()),
            Outcome::Unexpected { .. }
        ));
        assert!(matches!(
            judge(&ok, Some(&x), false, Changes::default()),
            Outcome::NoEffect { .. }
        ));
    }

    #[test]
    fn a_new_window_in_front_is_reported_without_listing_old_controls_as_gone() {
        let before = obs(
            1,
            "Editor",
            vec![el(1, Role::Button, "Save", None)],
            &["Draft"],
        );
        let after = obs(2, "Save As", vec![el(1, Role::Button, "Cancel", None)], &[]);
        let c = changes(&before, &after);
        assert_eq!(
            c.window.as_deref(),
            Some("now in front: \"Save As\" (app.exe)")
        );
        assert!(c.appeared.is_empty() && c.disappeared.is_empty() && c.text_gone.is_empty());
    }

    #[test]
    fn value_focus_and_controls_changes_in_one_window() {
        let mut total = el(1, Role::Edit, "Total", Some("12"));
        let before = obs(
            1,
            "Calc",
            vec![
                total.clone(),
                el(2, Role::Button, "Add", None),
                el(3, Role::Button, "Add", None),
            ],
            &["Ready"],
        );
        total.value = Some("15".into());
        total.focused = true;
        let after = obs(
            1,
            "Calc",
            vec![
                total,
                el(2, Role::Button, "Add", None),
                el(3, Role::Button, "Undo", None),
            ],
            &["Done"],
        );
        let c = changes(&before, &after);
        assert_eq!(c.changed, ["edit \"Total\": \"12\" -> \"15\""]);
        assert_eq!(c.focus.as_deref(), Some("focus on edit \"Total\""));
        // One of two "Add" buttons went away: counted, not hidden by the other.
        assert_eq!(c.disappeared, ["button \"Add\""]);
        assert_eq!(c.appeared, ["button \"Undo\""]);
        assert_eq!(c.text_appeared, ["Done"]);
        assert_eq!(c.text_gone, ["Ready"]);
        assert!(c.window.is_none());
    }

    #[test]
    fn appears_means_absent_before_and_present_after() {
        let before = obs(1, "A", vec![el(1, Role::Button, "Save", None)], &[]);
        let after = obs(
            1,
            "A",
            vec![el(1, Role::Button, "Save", None)],
            &["Saved at 10:42"],
        );
        assert!(met(&Expect::Appears("saved at".into()), &before, &after));
        assert!(
            !met(&Expect::Appears("save".into()), &before, &after),
            "already there"
        );
        assert!(met(&Expect::Disappears("Saved".into()), &after, &before));
        assert!(met(&Expect::Window("a".into()), &before, &after));
        let v = obs(
            1,
            "A",
            vec![el(1, Role::Edit, "Total", Some("1,284.50"))],
            &[],
        );
        assert!(met(
            &Expect::Value {
                of: "Total".into(),
                is: " 1,284.50".into()
            },
            &before,
            &v
        ));
        // Exact: a part of the value is not the value.
        assert!(!met(
            &Expect::Value {
                of: "Total".into(),
                is: "1,284".into()
            },
            &before,
            &v
        ));
        let typed = |v: &str| obs(1, "A", vec![el(1, Role::Edit, "Chars", Some(v))], &[]);
        let gains = |text: &str| Expect::Gains {
            of: "Chars".into(),
            text: text.into(),
        };
        assert!(met(&gains("xy"), &typed("ab0"), &typed("xyab0")));
        assert!(met(&gains("xy"), &typed("xy"), &typed("xyxy")));
        assert!(!met(&gains("xy"), &typed("xy"), &typed("xy")));
        assert!(!met(&gains(""), &typed("a"), &typed("ab")));
        assert!(!met(
            &Expect::Value {
                of: "Tot".into(),
                is: "1,284".into()
            },
            &before,
            &v
        ));
    }

    #[test]
    fn a_screen_with_no_change_keeps_its_signature() {
        let a = obs(1, "A", vec![el(1, Role::Button, "Save", None)], &["x"]);
        let b = obs(1, "A", vec![el(1, Role::Button, "Save", None)], &["x"]);
        assert_eq!(signature(&a), signature(&b));
        let c = obs(1, "A", vec![el(1, Role::Button, "Save", Some("1"))], &["x"]);
        assert_ne!(signature(&a), signature(&c));
    }

    fn at(mut e: Element, y: i32) -> Element {
        e.rect = Rect::new(100, y, 200, 30);
        e
    }

    #[test]
    fn scrolling_reads_back_only_as_one_shared_move_against_the_wheel() {
        let item = |n: &str, y| at(el(0, Role::ListItem, n, None), y);
        let before = obs(
            1,
            "W",
            vec![item("A", 100), item("B", 200), item("C", 300)],
            &[],
        );
        let down = obs(
            1,
            "W",
            vec![item("B", 140), item("C", 240), item("D", 340)],
            &[],
        );
        assert_eq!(
            scrolled(&before, &down, 1, 0).as_deref(),
            Some("the content moved up 60 px under the wheel (2 controls)")
        );
        // The content moved the other way: not what this wheel turn does.
        assert_eq!(scrolled(&before, &down, -1, 0), None);
        // Controls moving different distances, or one alone: not a scroll.
        let messy = obs(
            1,
            "W",
            vec![item("A", 70), item("B", 120), item("C", 300)],
            &[],
        );
        assert_eq!(scrolled(&before, &messy, 1, 0), None);
        let one = obs(
            1,
            "W",
            vec![item("A", 40), item("B", 200), item("C", 300)],
            &[],
        );
        assert_eq!(scrolled(&before, &one, 1, 0), None);
        // A scroll bar's page button that grows against the content's move
        // does not count against it.
        let mut page = el(0, Role::Button, "Vertical Large Increase", None);
        page.rect = Rect::new(500, 300, 16, 200);
        let mut grown = page.clone();
        grown.rect = Rect::new(500, 200, 16, 300);
        let with_bar = obs(1, "W", vec![item("A", 100), item("B", 200), page], &[]);
        let up = obs(1, "W", vec![item("A", 160), item("B", 260), grown], &[]);
        assert_eq!(
            scrolled(&with_bar, &up, -1, 0).as_deref(),
            Some("the content moved down 60 px under the wheel (2 controls)")
        );
    }

    #[test]
    fn a_click_reads_back_as_the_same_control_changing_state() {
        let mut off = el(1, Role::ListItem, "Display", None);
        off.selected = Some(false);
        let mut on = off.clone();
        on.selected = Some(true);
        let before = obs(1, "W", vec![off.clone()], &[]);
        let after = obs(1, "W", vec![on], &[]);
        assert!(read_back(&ReadBack::Control(off.clone()), &before, &after).is_some());
        assert!(read_back(&ReadBack::Control(off.clone()), &before, &before).is_none());
        // Two controls with that label: which one changed is unknown.
        let twice = obs(1, "W", vec![off.clone(), off.clone()], &[]);
        assert!(read_back(&ReadBack::Control(off), &twice, &after).is_none());
    }
}
