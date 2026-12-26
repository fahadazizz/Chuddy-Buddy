//! The brain's tools: their declarations (one set for every brain) and the
//! parsing of a call into an [`Action`]. A call that doesn't parse is never
//! guessed at: the brain is told what was wrong and chooses again.

use buddy_see::hands::Expect;
use serde_json::{Value, json};

/// What the brain expects an action to change, as it said it. Turned into
/// the hands' [`Expect`] when it makes sense; when it doesn't, the action is
/// judged by what changed and the brain is told its expectation was unclear.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpectSpec {
    pub raw: Value,
    pub expect: Option<Expect>,
}

impl ExpectSpec {
    pub fn parse(v: Option<&Value>) -> Self {
        // The compact form: "appears Saved", "value Total = 15".
        if let Some(t) = v.and_then(Value::as_str) {
            return Self::parse_text(t);
        }
        let raw = v.cloned().unwrap_or(Value::Null);
        let s = |k: &str| {
            raw.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        let kind = s("kind").unwrap_or_default().to_lowercase();
        let (phrase, of) = (s("phrase"), s("of"));
        let expect = match kind.as_str() {
            "window" => phrase.map(Expect::Window),
            "appears" | "appear" => phrase.map(Expect::Appears),
            "disappears" | "disappear" => phrase.map(Expect::Disappears),
            "value" => match (of, phrase) {
                (Some(of), Some(is)) => Some(Expect::Value { of, is }),
                _ => None,
            },
            "gains" => match (of, phrase) {
                (Some(of), Some(text)) => Some(Expect::Gains { of, text }),
                _ => None,
            },
            "changed" | "changes" => of.or(phrase).map(Expect::Changed),
            "focus" | "focused" => phrase.or(of).map(Expect::Focus),
            _ => None,
        };
        Self { raw, expect }
    }

    /// "kind rest": window / appears / disappears / focus take a phrase;
    /// "value NAME = TEXT", "gains NAME + TEXT", "changed NAME".
    fn parse_text(t: &str) -> Self {
        let t = t.trim();
        let (kind, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        let kind = kind.trim_end_matches(':').to_lowercase();
        let rest = unrole(rest);
        let rest = rest.as_str();
        let split = |sep: char| {
            rest.split_once(sep)
                .map(|(a, b)| (unrole(a), unrole(b)))
                .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        };
        let mut raw = serde_json::Map::new();
        raw.insert("kind".into(), json!(kind));
        let phrase = (!rest.is_empty()).then(|| rest.to_owned());
        let expect = match kind.as_str() {
            "window" => phrase
                .as_deref()
                .map(|w| {
                    // The outcome lines' own words, copied back.
                    let w = w
                        .strip_prefix("title now")
                        .or_else(|| w.strip_prefix("now in front:"))
                        .unwrap_or(w);
                    unrole(w)
                })
                .filter(|w| !w.is_empty())
                .map(Expect::Window),
            "appears" | "appear" | "shows" => phrase.clone().map(Expect::Appears),
            "disappears" | "disappear" | "gone" => phrase.clone().map(Expect::Disappears),
            "focus" | "focused" => phrase.clone().map(Expect::Focus),
            "changed" | "changes" => phrase.clone().map(Expect::Changed),
            "value" => split('=').map(|(of, is)| {
                raw.insert("of".into(), json!(of));
                raw.insert("phrase".into(), json!(is));
                Expect::Value { of, is }
            }),
            "gains" => split('+').map(|(of, text)| {
                raw.insert("of".into(), json!(of));
                raw.insert("phrase".into(), json!(text));
                Expect::Gains { of, text }
            }),
            _ => None,
        };
        if !raw.contains_key("phrase")
            && let Some(p) = phrase
        {
            raw.insert("phrase".into(), json!(p));
        }
        raw.insert("text".into(), json!(t));
        Self {
            raw: Value::Object(raw),
            expect,
        }
    }

    pub fn none() -> Self {
        Self {
            raw: Value::Null,
            expect: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Press,
    Toggle,
    Select,
    Open,
    Expand,
    Collapse,
    Focus,
    ScrollIntoView,
    SetText,
}

impl Verb {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "press" | "invoke" | "click" => Self::Press,
            "toggle" | "check" | "uncheck" => Self::Toggle,
            "select" => Self::Select,
            "open" | "double_click" => Self::Open,
            "expand" => Self::Expand,
            "collapse" | "close" => Self::Collapse,
            "focus" => Self::Focus,
            "scroll_into_view" => Self::ScrollIntoView,
            "set_text" => Self::SetText,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Press => "press",
            Self::Toggle => "toggle",
            Self::Select => "select",
            Self::Open => "open",
            Self::Expand => "expand",
            Self::Collapse => "collapse",
            Self::Focus => "focus",
            Self::ScrollIntoView => "scroll to",
            Self::SetText => "set the text of",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Click,
    DoubleClick,
    RightClick,
    Hover,
}

/// Where a pointer gesture lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    Control(u32),
    /// 0-1000 across and down the active window.
    InWindow {
        x: u16,
        y: u16,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Act {
        control: u32,
        verb: Verb,
        text: Option<String>,
        expect: ExpectSpec,
    },
    Type {
        control: u32,
        text: String,
        expect: ExpectSpec,
    },
    Keys {
        keys: String,
        expect: ExpectSpec,
    },
    Point {
        at: Spot,
        gesture: Gesture,
        expect: ExpectSpec,
    },
    Scroll {
        control: Option<u32>,
        down: bool,
        until: Option<String>,
    },
    Open {
        what: String,
    },
    /// A PowerShell command, run as the person (PLAN.md §7.2).
    Run {
        command: String,
        expect: ExpectSpec,
    },
    Switch {
        window: String,
    },
    Wait {
        expect: ExpectSpec,
        seconds: u32,
    },
    Ask {
        question: String,
    },
    Done {
        summary: String,
        evidence: String,
    },
    Cannot {
        reason: String,
    },
}

impl Action {
    /// The control the action works on, if any.
    pub fn control(&self) -> Option<u32> {
        match self {
            Self::Act { control, .. } | Self::Type { control, .. } => Some(*control),
            Self::Point {
                at: Spot::Control(c),
                ..
            } => Some(*c),
            Self::Scroll { control, .. } => *control,
            _ => None,
        }
    }

    /// What the brain expects it to change, if it said.
    pub fn expect(&self) -> Option<&ExpectSpec> {
        match self {
            Self::Act { expect, .. }
            | Self::Type { expect, .. }
            | Self::Keys { expect, .. }
            | Self::Point { expect, .. }
            | Self::Wait { expect, .. }
            | Self::Run { expect, .. } => Some(expect),
            _ => None,
        }
    }

    /// Whether it changes anything on the PC (as opposed to asking,
    /// finishing or waiting).
    pub fn acts(&self) -> bool {
        !matches!(
            self,
            Self::Ask { .. } | Self::Done { .. } | Self::Cannot { .. } | Self::Wait { .. }
        )
    }

    /// The same action on the same target, for spotting repeats.
    pub fn signature(&self) -> String {
        match self {
            Self::Act {
                control,
                verb,
                text,
                ..
            } => format!("act {control} {verb:?} {text:?}"),
            Self::Type { control, text, .. } => format!("type {control} {text:?}"),
            Self::Keys { keys, .. } => format!("keys {}", keys.to_lowercase()),
            Self::Point { at, gesture, .. } => format!("point {at:?} {gesture:?}"),
            Self::Scroll {
                control,
                down,
                until,
            } => format!("scroll {control:?} {down} {until:?}"),
            Self::Open { what } => format!("open {}", what.to_lowercase()),
            Self::Run { command, .. } => format!("run {}", command.trim()),
            Self::Switch { window } => format!("switch {}", window.to_lowercase()),
            Self::Wait { .. } => "wait".into(),
            Self::Ask { question } => format!("ask {question}"),
            Self::Done { .. } => "done".into(),
            Self::Cannot { .. } => "cannot".into(),
        }
    }
}

/// One parsed call: the action and the brain's carried notes.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub action: Action,
    /// The brain's own short plan and progress, given back next step.
    pub note: Option<String>,
    /// The name the brain gave the control it means, checked against the
    /// control's number before anything is done.
    pub named: Option<String>,
}

/// Turns a tool call into a [`Call`]; Err says plainly what was wrong.
pub fn parse(name: &str, args: &Value) -> Result<Call, String> {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|t| !t.trim().is_empty())
    };
    let need = |k: &str| s(k).ok_or_else(|| format!("`{name}` needs `{k}`"));
    let num = |k: &str| {
        args.get(k).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                .or_else(|| v.as_str().and_then(|t| t.trim().parse().ok()))
        })
    };
    let control = |k: &str| {
        num(k)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("`{name}` needs `{k}`: a control's number"))
    };
    let expect = || ExpectSpec::parse(args.get("expect"));
    let action = match name {
        "act" => {
            let verb_s = need("verb")?;
            let verb = Verb::parse(&verb_s.to_lowercase())
                .ok_or_else(|| format!("`act` has no verb `{verb_s}`"))?;
            let text = s("text");
            if verb == Verb::SetText && text.is_none() {
                return Err("`act` with set_text needs `text`".into());
            }
            Action::Act {
                control: control("control")?,
                verb,
                text,
                expect: expect(),
            }
        }
        "type_text" => Action::Type {
            control: control("control")?,
            text: args
                .get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .ok_or("`type_text` needs `text`")?
                .to_owned(),
            expect: expect(),
        },
        "keys" => Action::Keys {
            keys: need("keys")?,
            expect: expect(),
        },
        "point" => {
            let gesture = match s("gesture").as_deref().map(str::to_lowercase).as_deref() {
                Some("click") | None => Gesture::Click,
                Some("double_click") => Gesture::DoubleClick,
                Some("right_click") => Gesture::RightClick,
                Some("hover") => Gesture::Hover,
                Some(g) => return Err(format!("`point` has no gesture `{g}`")),
            };
            // A control given with a position too (copied from the screen
            // text) is taken by its number: its name is checked against the
            // `name` given, so a number meant for another control is refused.
            let at = match (num("control"), num("x"), num("y")) {
                (Some(c), _, _) => Spot::Control(
                    u32::try_from(c).map_err(|_| "`point`: no such control".to_string())?,
                ),
                (None, Some(x), Some(y)) if x <= 1000 && y <= 1000 => Spot::InWindow {
                    x: x as u16,
                    y: y as u16,
                },
                _ => {
                    return Err(
                        "`point` needs `control`, or `x` and `y` from 0 to 1000".to_string()
                    );
                }
            };
            Action::Point {
                at,
                gesture,
                expect: expect(),
            }
        }
        "scroll" => Action::Scroll {
            control: num("control").and_then(|n| u32::try_from(n).ok()),
            down: s("direction").is_none_or(|d| !d.eq_ignore_ascii_case("up")),
            until: s("until"),
        },
        "open" => Action::Open {
            what: need("what")?,
        },
        "run" => Action::Run {
            command: need("command")?,
            expect: expect(),
        },
        "switch_window" => Action::Switch {
            window: need("window")?,
        },
        "wait" => Action::Wait {
            expect: expect(),
            seconds: num("seconds").unwrap_or(5).clamp(1, 30) as u32,
        },
        "ask" => Action::Ask {
            question: need("question")?,
        },
        "done" => Action::Done {
            summary: need("summary")?,
            evidence: need("evidence")?,
        },
        "cannot" => Action::Cannot {
            reason: need("reason")?,
        },
        other => return Err(format!("there is no tool `{other}`")),
    };
    Ok(Call {
        action,
        note: s("note"),
        named: s("name"),
    })
}

/// A control as the screen lists it (`edit "Name"`, `list_item "a.txt"`)
/// to the bare name or text the checks compare, and stray quotes off.
fn unrole(s: &str) -> String {
    let s = s.trim();
    if let Some((role, rest)) = s.split_once(char::is_whitespace) {
        let rest = rest.trim();
        if !role.is_empty()
            && role.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            && rest.len() >= 2
            && rest.starts_with('"')
            && rest.ends_with('"')
        {
            return rest[1..rest.len() - 1].trim().to_owned();
        }
    }
    s.trim_matches('"').trim().to_owned()
}

/// Buddy's tools, JSON-schema style (lower-case types), the same for every
/// brain. Kept short on purpose: measured on Live, the first version's
/// declarations cost 4,860 tokens a step of a free 65,000-a-minute budget;
/// how to write `expect` is explained once in the instructions instead.
pub fn declarations() -> Vec<Value> {
    let e = json!({"type": "string", "description": "What will change, e.g. \"appears Saved\" (see Expect)."});
    let n =
        json!({"type": "string", "description": "Your plan and progress, kept for the next step."});
    let m = json!({"type": "string", "description": "The control's name as shown."});
    let c = json!({"type": "integer", "description": "The control's number."});
    let s = json!({"type": "string"});
    vec![
        json!({"name": "act", "description": "Use a numbered control as its app intends. press does what one click does: a list item is selected, not opened. open does what a double-click does: a folder, file or message opens (check the window title or contents changed before you rely on it).",
            "parameters": {"type": "object", "properties": {"control": c, "name": m,
                "verb": {"type": "string", "enum": ["press", "open", "toggle", "select", "expand", "collapse", "focus", "scroll_into_view", "set_text"]},
                "text": {"type": "string", "description": "For set_text: the whole new value."},
                "expect": e, "note": n}, "required": ["control", "name", "verb", "expect"]}}),
        json!({"name": "type_text", "description": "Type at the caret of a numbered field; a final new line presses Enter.",
            "parameters": {"type": "object", "properties": {"control": c, "name": m, "text": s, "expect": e, "note": n},
                "required": ["control", "name", "text", "expect"]}}),
        json!({"name": "keys", "description": "Press keys in the front window: one (\"ctrl+s\", \"enter\") or several in turn, space-separated (\"2 4 0\").",
            "parameters": {"type": "object", "properties": {"keys": s, "expect": e, "note": n}, "required": ["keys", "expect"]}}),
        json!({"name": "point", "description": "Mouse gesture on a control, or at x,y (0-1000 across and down the window). Last resort.",
            "parameters": {"type": "object", "properties": {"control": c, "name": m,
                "x": {"type": "integer"}, "y": {"type": "integer"},
                "gesture": {"type": "string", "enum": ["click", "double_click", "right_click", "hover"]},
                "expect": e, "note": n}, "required": ["gesture", "expect"]}}),
        json!({"name": "scroll", "description": "Scroll a control or the window, until a text shows if given.",
            "parameters": {"type": "object", "properties": {"control": c, "name": m,
                "direction": {"type": "string", "enum": ["down", "up"]}, "until": s, "note": n}}}),
        json!({"name": "open", "description": "Open an app by its Start menu name, a file or folder by full path, or a web address.",
            "parameters": {"type": "object", "properties": {"what": s, "note": n}, "required": ["what"]}}),
        json!({"name": "switch_window", "description": "Bring an open window to the front by its title.",
            "parameters": {"type": "object", "properties": {"window": s, "note": n}, "required": ["window"]}}),
        json!({"name": "wait", "description": "Wait up to some seconds for something to show.",
            "parameters": {"type": "object", "properties": {"expect": e, "seconds": {"type": "integer"}, "note": n}, "required": ["expect", "seconds"]}}),
        json!({"name": "ask", "description": "Ask the person a short question.",
            "parameters": {"type": "object", "properties": {"question": s, "note": n}, "required": ["question"]}}),
        json!({"name": "done", "description": "The goal is met, as the screen shows.",
            "parameters": {"type": "object", "properties": {"summary": {"type": "string", "description": "For the person; the answer if they asked for information."},
                "evidence": {"type": "string", "description": "Text copied exactly from the screen that shows it."}},
                "required": ["summary", "evidence"]}}),
        json!({"name": "cannot", "description": "The goal can't be reached.",
            "parameters": {"type": "object", "properties": {"reason": s}, "required": ["reason"]}}),
    ]
}

/// The same declarations with upper-case schema types, as the Live API's
/// function declarations take them.
pub fn upper_case_types(mut tools: Vec<Value>) -> Vec<Value> {
    fn up(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    match (k.as_str(), &mut *x) {
                        ("type", Value::String(s)) => *s = s.to_uppercase(),
                        // Property names are data, not schema: only recurse
                        // into their schemas.
                        _ => up(x),
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(up),
            _ => {}
        }
    }
    for t in &mut tools {
        up(&mut t["parameters"]);
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_act_with_its_expectation() {
        let c = parse(
            "act",
            &json!({"control": 30, "verb": "press", "expect": {"kind": "value", "of": "Display", "phrase": "1"}, "note": "start"}),
        )
        .unwrap();
        assert_eq!(c.note.as_deref(), Some("start"));
        let Action::Act {
            control,
            verb,
            expect,
            ..
        } = c.action
        else {
            panic!()
        };
        assert_eq!((control, verb), (30, Verb::Press));
        assert_eq!(
            expect.expect,
            Some(Expect::Value {
                of: "Display".into(),
                is: "1".into()
            })
        );
    }

    #[test]
    fn compact_expectations_are_read() {
        let e = |t: &str| ExpectSpec::parse(Some(&json!(t))).expect;
        assert_eq!(
            e("appears Display is 84"),
            Some(Expect::Appears("Display is 84".into()))
        );
        assert_eq!(
            e("window: Untitled - Notepad"),
            Some(Expect::Window("Untitled - Notepad".into()))
        );
        assert_eq!(
            e("value Name = Grace Hopper"),
            Some(Expect::Value {
                of: "Name".into(),
                is: "Grace Hopper".into()
            })
        );
        assert_eq!(
            e("gains Message + hello"),
            Some(Expect::Gains {
                of: "Message".into(),
                text: "hello".into()
            })
        );
        assert_eq!(e("value Name"), None, "no value given");
        assert_eq!(e("sparkles x"), None);
        // A control written as the screen lists it.
        assert_eq!(
            e("value edit \"beta\" = beta-final"),
            Some(Expect::Value {
                of: "beta".into(),
                is: "beta-final".into()
            })
        );
        assert_eq!(
            e("appears list_item \"a b.txt\""),
            Some(Expect::Appears("a b.txt".into()))
        );
        assert_eq!(
            e("appears Total is 5"),
            Some(Expect::Appears("Total is 5".into()))
        );
        // The phrase is kept for judging an Unexpected change.
        assert_eq!(
            ExpectSpec::parse(Some(&json!("value Display = 84"))).raw["phrase"],
            "84"
        );
    }

    #[test]
    fn an_unknown_expectation_is_kept_but_not_checked() {
        let e = ExpectSpec::parse(Some(&json!({"kind": "sparkles", "phrase": "x"})));
        assert_eq!(e.expect, None);
        assert_eq!(e.raw["kind"], "sparkles");
    }

    #[test]
    fn bad_calls_say_what_is_wrong() {
        assert!(
            parse("act", &json!({"verb": "press"}))
                .unwrap_err()
                .contains("control")
        );
        assert!(
            parse("act", &json!({"control": 1, "verb": "set_text"}))
                .unwrap_err()
                .contains("text")
        );
        assert!(
            parse("teleport", &json!({}))
                .unwrap_err()
                .contains("no tool")
        );
        assert!(parse("point", &json!({"x": 2000, "y": 5})).is_err());
        assert!(
            parse("done", &json!({"summary": "ok"}))
                .unwrap_err()
                .contains("evidence")
        );
    }

    #[test]
    fn a_point_with_a_control_and_a_position_goes_by_the_control() {
        let a = parse(
            "point",
            &json!({"control": 45, "name": "Archive", "x": 473, "y": 171, "gesture": "double_click"}),
        )
        .unwrap();
        assert!(
            matches!(
                a.action,
                Action::Point {
                    at: Spot::Control(45),
                    gesture: Gesture::DoubleClick,
                    ..
                }
            ),
            "{a:?}"
        );
    }

    #[test]
    fn numbers_given_as_text_or_floats_are_taken() {
        let c = parse(
            "act",
            &json!({"control": "7", "verb": "press", "expect": {}}),
        )
        .unwrap();
        assert_eq!(c.action.control(), Some(7));
        let c = parse(
            "act",
            &json!({"control": 7.0, "verb": "press", "expect": {}}),
        )
        .unwrap();
        assert_eq!(c.action.control(), Some(7));
    }

    #[test]
    fn live_types_are_upper_case_and_property_names_untouched() {
        let t = upper_case_types(declarations());
        assert_eq!(t[0]["parameters"]["type"], "OBJECT");
        assert_eq!(
            t[0]["parameters"]["properties"]["control"]["type"],
            "INTEGER"
        );
        // A property literally named "type" would be data, not a schema type;
        // none of Buddy's tools has one, and the enum values stay as written.
        assert_eq!(t[0]["parameters"]["properties"]["verb"]["enum"][0], "press");
    }
}
