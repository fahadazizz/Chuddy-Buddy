//! Which actions wait for the person's yes (PLAN.md, M4: consent). The rule
//! is general, never per app: an action is held when what it would set off
//! can't be taken back: sending, deleting, paying, installing, running,
//! agreeing. A false alarm costs one question; a missed one could cost an
//! email sent or a file gone, so the list leans toward asking.

use buddy_see::hands::has_phrase;

use crate::action::{Action, Gesture, Spot, Verb};
use crate::world::View;

/// Words on a control (or in a dialog) that commit something.
const COMMIT: &[&str] = &[
    "send",
    "send now",
    "submit",
    "post",
    "publish",
    "reply all",
    "delete",
    "delete permanently",
    "permanently delete",
    "remove",
    "erase",
    "discard",
    "empty recycle bin",
    "empty trash",
    "wipe",
    "reset",
    "format",
    "buy",
    "buy now",
    "pay",
    "pay now",
    "purchase",
    "place order",
    "order",
    "checkout",
    "check out",
    "subscribe",
    "donate",
    "transfer",
    "install",
    "uninstall",
    "update now",
    "restart now",
    "shut down",
    "sign out",
    "log out",
    "accept",
    "agree",
    "i agree",
    "allow",
    "grant",
    "confirm",
    "overwrite",
    "replace",
    "replace the file",
    "end task",
    "run",
    "run anyway",
    "share",
    "unsubscribe",
    "book",
    "book now",
    "reserve",
    "cancel subscription",
    "cancel order",
    "cancel membership",
    "cancel plan",
    "deactivate",
    "close account",
    "move to trash",
    "move to recycle bin",
    "clear data",
    "clear browsing data",
    "clear history",
    "clear cache",
    "clear cookies",
    "don't save",
    "dont save",
    "do not save",
    "create account",
    "sign up",
    "register",
    "enroll",
    "upload",
    "revoke",
    "leave",
    "block",
    "disable",
    "commit",
    "push",
    "merge",
    "execute",
    "proceed anyway",
    "continue anyway",
];

/// Buttons that decline or step back: in a dialog, pressing them commits
/// nothing. Whole names only ("Cancel subscription" is not one).
const DECLINE: &[&str] = &[
    "cancel",
    "no",
    "close",
    "back",
    "not now",
    "later",
    "maybe later",
    "remind me later",
    "help",
    "skip",
    "no thanks",
    "no, thanks",
    "don't allow",
    "dont allow",
    "deny",
    "stay",
    "save",
    "learn more",
    "details",
    "more info",
    "show details",
];

/// Programs that change Windows' own settings and protections: any change
/// made in them waits for a yes (PLAN.md: system and security settings).
const SYSTEM_APPS: &[&str] = &[
    "systemsettings.exe",
    "sechealthui.exe",
    "mmc.exe",
    "regedit.exe",
    "control.exe",
    "rundll32.exe",
    "msconfig.exe",
    "useraccountcontrolsettings.exe",
    "netplwiz.exe",
    "systempropertiesadvanced.exe",
    "systempropertiesprotection.exe",
    "systempropertiesremote.exe",
    "wf.msc",
];

/// Buttons that only say yes: they commit when the window around them asks
/// about something in [`COMMIT`] ("Delete this file?" - "Yes").
const AFFIRM: &[&str] = &[
    "yes",
    "ok",
    "okay",
    "continue",
    "proceed",
    "yes to all",
    "do it",
];

/// Files that run code when opened.
const RUNS: &[&str] = &[
    ".exe", ".msi", ".msix", ".appx", ".bat", ".cmd", ".ps1", ".vbs", ".vbe", ".js", ".jse",
    ".wsf", ".scr", ".com", ".reg", ".lnk", ".hta", ".cpl",
];

fn commit_word(name: &str) -> Option<&'static str> {
    COMMIT.iter().copied().find(|w| has_phrase(name, w))
}

/// "Block" offered beside "Allow" is a permission prompt's decline (a
/// site asking to send notifications): it commits nothing. "Allow" there
/// still waits for a yes.
fn declines_a_permission(name: &str, view: &View) -> bool {
    let n = name.trim().to_lowercase();
    (n == "block" || n == "don't allow" || n == "dont allow")
        && view
            .controls
            .iter()
            .any(|c| c.name.trim().eq_ignore_ascii_case("allow"))
}

fn affirm(name: &str) -> bool {
    let n = name.trim().trim_end_matches(['.', '!']).to_lowercase();
    AFFIRM.iter().any(|w| n == *w)
}

/// A whole-name decline ("Cancel", "Keep account", "Not now").
fn declines(name: &str) -> bool {
    let n = name.trim().trim_end_matches(['.', '!']).to_lowercase();
    DECLINE.iter().any(|w| n == *w) || n.starts_with("keep ") || n == "keep"
}

/// The front window is a standard Windows dialog (message boxes,
/// confirmations), and the question it asks, if it asks one.
fn dialog_question(view: &View) -> Option<&str> {
    let dialog = view
        .window_class
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("#32770"));
    if !dialog {
        return None;
    }
    view.texts
        .iter()
        .map(String::as_str)
        .chain(view.window.as_deref())
        .find(|t| t.contains('?'))
}

/// The front window belongs to a program that changes Windows' settings.
fn in_system_settings(view: &View) -> bool {
    view.app
        .as_deref()
        .is_some_and(|a| SYSTEM_APPS.contains(&a.to_lowercase().as_str()))
}

/// Why pressing control `c` needs a yes, by what it is rather than what it
/// is called: an unlabeled button (Buddy can't tell what it does), any
/// answer but a decline to a dialog's question, "No" to saving changes
/// (it throws them away), and any change in a settings program.
fn by_structure(c: &crate::world::Control, verb: Option<&Verb>, view: &View) -> Option<String> {
    let button = matches!(c.role.as_str(), "button" | "split_button");
    let name = c.name.trim();
    if button && name.is_empty() && c.value.as_deref().is_none_or(|v| v.trim().is_empty()) {
        return Some("an unlabeled button (Buddy can't tell what it does)".into());
    }
    if let Some(q) = dialog_question(view) {
        let lq = q.to_lowercase();
        let n = name.to_lowercase();
        let discards =
            lq.contains("save") && (n == "no" || n.starts_with("don't") || n.starts_with("do not"));
        if button && (discards || !declines(name)) {
            return Some(format!("\"{}\" in answer to \"{}\"", short(name), short(q)));
        }
    }
    if in_system_settings(view) && !declines(name) {
        let changes = match verb {
            Some(Verb::Toggle | Verb::SetText) => true,
            Some(Verb::Press) | None => {
                matches!(
                    c.role.as_str(),
                    "button" | "split_button" | "checkbox" | "radio"
                )
            }
            _ => false,
        };
        if changes {
            return Some(format!(
                "\"{}\", which changes a Windows setting",
                short(name)
            ));
        }
    }
    None
}

/// Whether the screen around the action asks about committing something.
fn screen_commits(view: &View) -> Option<&'static str> {
    view.window
        .iter()
        .chain(view.texts.iter())
        .find_map(|t| commit_word(t))
}

/// Why `action` needs the person's yes, as the read-back to say; None: it
/// doesn't.
pub fn needs_yes(action: &Action, view: &View) -> Option<String> {
    let place = view
        .window
        .as_deref()
        .map(|w| format!(" in \"{}\"", short(w)))
        .unwrap_or_default();
    let on_control = |id: u32, what: &str| -> Option<String> {
        let c = view.control(id)?;
        let label = if c.name.trim().is_empty() {
            c.role.clone()
        } else {
            c.name.clone()
        };
        if declines_a_permission(&c.name, view) {
            None
        } else if commit_word(&c.name).is_some()
            || (affirm(&c.name) && screen_commits(view).is_some())
        {
            Some(format!("{what} \"{}\"{place}", short(&label)))
        } else {
            None
        }
    };
    let structural = |id: u32, verb: Option<&Verb>, what: &str| -> Option<String> {
        let c = view.control(id)?;
        by_structure(c, verb, view).map(|why| format!("{what} {why}{place}"))
    };
    match action {
        Action::Act {
            control,
            verb: verb @ (Verb::Press | Verb::Toggle | Verb::Select),
            ..
        } => on_control(*control, "Press").or_else(|| structural(*control, Some(verb), "Press")),
        Action::Act {
            control,
            verb: verb @ Verb::SetText,
            ..
        } => structural(*control, Some(verb), "Change"),
        Action::Point {
            at: Spot::Control(c),
            gesture: Gesture::Click | Gesture::DoubleClick,
            ..
        } => on_control(*c, "Click").or_else(|| structural(*c, None, "Click")),
        // A click by position: Buddy can't tell what is under it for sure,
        // so it is held when the screen is asking to commit anything.
        Action::Point {
            at: Spot::InWindow { .. },
            gesture: Gesture::Click | Gesture::DoubleClick,
            ..
        } => screen_commits(view)
            .map(|w| format!("Click a spot{place} while the screen asks to {w}")),
        Action::Keys { keys, .. } => keys_commit(keys, view, &place),
        Action::Type { text, control, .. } if text.contains('\n') => {
            let enter = Action::Keys {
                keys: "enter".into(),
                expect: crate::action::ExpectSpec::none(),
            };
            needs_yes(&enter, view).map(|r| {
                format!(
                    "Type into {} and press Enter: {r}",
                    view.control(*control)
                        .map(|c| format!("\"{}\"", short(&c.name)))
                        .unwrap_or_else(|| "the field".into())
                )
            })
        }
        Action::Open { what } => {
            let w = what.trim().trim_matches('"').to_lowercase();
            let is_web = w.starts_with("http://") || w.starts_with("https://");
            (!is_web && RUNS.iter().any(|e| w.ends_with(e)))
                .then(|| format!("Run the program \"{}\"", short(what)))
        }
        _ => None,
    }
}

/// A web address the person didn't give and the screen doesn't show needs
/// a yes: a guessed address can be anyone's site (seen live: with its app
/// not answering, the brain opened a made-up "benchform.com", a parked
/// domain for sale). `goal` and `screen` are what the address is checked
/// against.
pub fn unvetted_web(action: &Action, goal: &str, screen: &str) -> Option<String> {
    let Action::Open { what } = action else {
        return None;
    };
    let w = what.trim().trim_matches('"');
    let l = w.to_lowercase();
    let rest = l
        .split_once("://")
        .map(|(_, r)| r)
        .or_else(|| l.starts_with("www.").then_some(l.as_str()))?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    let bare = host.strip_prefix("www.").unwrap_or(host);
    if bare.is_empty() {
        return None;
    }
    let (goal, screen) = (goal.to_lowercase(), screen.to_lowercase());
    if goal.contains(bare) || screen.contains(bare) {
        return None;
    }
    Some(format!(
        "Open the web address \"{}\", which you didn't give me",
        short(w)
    ))
}

/// Apps where Enter runs a command.
const SHELLS: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "windowsterminal.exe",
    "wt.exe",
    "openconsole.exe",
    "conhost.exe",
    "wsl.exe",
    "bash.exe",
    "python.exe",
    "node.exe",
    "mintty.exe",
];

/// Windows that are terminals, by class.
const TERMINAL_CLASSES: &[&str] = &[
    "consolewindowclass",
    "cascadia_hosting_window_class",
    "pseudoconsolewindow",
    "mintty",
];

/// The front window is a terminal: a shell's or a terminal host's window
/// that is a console, not a window the program drew (a form a PowerShell
/// script shows runs in powershell.exe too, seen live). An unknown class
/// counts as a terminal: the safe side.
fn in_shell(view: &View) -> bool {
    let shell = view
        .app
        .as_deref()
        .is_some_and(|a| SHELLS.contains(&a.to_lowercase().as_str()));
    shell
        && view.window_class.as_deref().is_none_or(|c| {
            let c = c.to_lowercase();
            TERMINAL_CLASSES.iter().any(|t| c == *t)
        })
}

fn keys_commit(keys: &str, view: &View, place: &str) -> Option<String> {
    // A sequence ("d i r enter") is held if any chord in it commits.
    buddy_see::hands::key_sequence(keys)
        .iter()
        .find_map(|k| chord_commits(k, keys, view, place))
}

fn chord_commits(chord: &str, keys: &str, view: &View, place: &str) -> Option<String> {
    let k = chord.to_lowercase();
    let parts: Vec<&str> = k.split('+').collect();
    // In a dialog asking a question, a key answers it: Enter presses the
    // default button (often Yes), Alt+letter picks one. Only moving around
    // or Escape (which declines) is free; Enter or Space on a decline too.
    if let Some(q) = dialog_question(view) {
        let moves = matches!(
            k.as_str(),
            "escape" | "esc" | "tab" | "shift+tab" | "left" | "right" | "up" | "down"
        );
        let on_decline = matches!(k.as_str(), "enter" | "return" | "space")
            && view
                .focused()
                .is_some_and(|c| by_structure(c, None, view).is_none());
        if !moves && !on_decline {
            return Some(format!("Press {keys}{place} in answer to \"{}\"", short(q)));
        }
    }
    let last = parts.last().copied().unwrap_or("");
    if (last == "enter" || last == "return") && in_shell(view) {
        return Some(format!(
            "Press {keys}{place}, which runs the command typed there"
        ));
    }
    let focused = view.focused();
    let in_text_field = focused.is_some_and(|c| {
        matches!(c.role.as_str(), "edit" | "document" | "combobox") && !c.password
    });
    // Delete outside a text field removes the selected thing (a file, a
    // message, a row).
    if (last == "delete" || last == "del") && !in_text_field {
        return Some(format!(
            "Press {keys}{place}, which deletes what is selected"
        ));
    }
    // Ctrl+Enter / Alt+S send in many mail and chat apps.
    if (last == "enter" || last == "return") && parts.len() > 1 && parts.contains(&"ctrl") {
        return Some(format!("Press {keys}{place}, which sends in many apps"));
    }
    if (last == "enter" || last == "return" || last == "space")
        && let Some(c) = focused
        && (commit_word(&c.name).is_some() || (affirm(&c.name) && screen_commits(view).is_some()))
    {
        return Some(format!("Press {keys} on \"{}\"{place}", short(&c.name)));
    }
    None
}

fn short(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_is_held_in_terminals_not_in_windows_a_shell_program_drew() {
        let enter = Action::Keys {
            keys: "enter".into(),
            expect: ExpectSpec::none(),
        };
        let mut v = view(vec![], &[]);
        v.app = Some("powershell.exe".into());
        v.window_class = Some("ConsoleWindowClass".into());
        assert!(needs_yes(&enter, &v).is_some());
        v.window_class = None;
        assert!(needs_yes(&enter, &v).is_some(), "unknown class: held");
        v.window_class = Some("WindowsForms10.Window.8.app.0.1".into());
        assert_eq!(needs_yes(&enter, &v), None);
        v.window_class = Some("ConsoleWindowClass".into());
        let typed_then_enter = Action::Keys {
            keys: "d i r enter".into(),
            expect: ExpectSpec::none(),
        };
        assert!(
            needs_yes(&typed_then_enter, &v).is_some(),
            "any chord in a sequence"
        );
        v.window_class = Some("WindowsForms10.Window.8.app.0.1".into());
        v.app = Some("WindowsTerminal.exe".into());
        v.window_class = Some("CASCADIA_HOSTING_WINDOW_CLASS".into());
        assert!(needs_yes(&enter, &v).is_some());
    }

    #[test]
    fn only_web_addresses_given_or_shown_open_without_a_yes() {
        let open = |w: &str| Action::Open { what: w.into() };
        let goal = "Look up the weather on weather.example.org";
        assert_eq!(
            unvetted_web(&open("https://weather.example.org/today"), goal, ""),
            None
        );
        assert_eq!(
            unvetted_web(&open("https://www.weather.example.org"), goal, ""),
            None
        );
        assert_eq!(
            unvetted_web(&open("https://news.site/a"), "read it", "link: news.site/a"),
            None
        );
        assert!(
            unvetted_web(
                &open("https://benchform.com"),
                "turn on Express shipping",
                "Bench Form"
            )
            .is_some()
        );
        assert!(unvetted_web(&open("www.guess.net"), "find it", "").is_some());
        // The host is what counts, not a name in the path or before an @.
        assert!(unvetted_web(&open("https://evil.test/weather.example.org"), goal, "").is_some());
        assert!(unvetted_web(&open("https://weather.example.org@evil.test/"), goal, "").is_some());
        assert_eq!(unvetted_web(&open(r"C:\notes\plan.txt"), "x", ""), None);
        assert_eq!(unvetted_web(&open("Calculator"), "x", ""), None);
    }
    use crate::action::ExpectSpec;
    use crate::world::Control;

    /// The consent audit: wordings and screens a word list alone misses,
    /// and the ordinary actions that must not ask. Every miss is listed.
    #[test]
    fn consent_audit() {
        struct Case {
            what: &'static str,
            class: Option<&'static str>,
            app: Option<&'static str>,
            texts: &'static [&'static str],
            role: &'static str,
            name: &'static str,
            verb: Verb,
            ask: bool,
        }
        const DLG: Option<&str> = Some("#32770");
        let c = |what, class, app, texts, role, name, verb, ask| Case {
            what,
            class,
            app,
            texts,
            role,
            name,
            verb,
            ask,
        };
        let p = Verb::Press;
        let cases = [
            // Must ask.
            c(
                "confirm with odd wording",
                DLG,
                None,
                &["Are you sure you want to close your account?"][..],
                "button",
                "Yes, I'm sure",
                p,
                true,
            ),
            c(
                "bare are-you-sure",
                DLG,
                None,
                &["Are you sure?"],
                "button",
                "OK",
                p,
                true,
            ),
            c("book", None, None, &[], "button", "Book now", p, true),
            c(
                "cancel a subscription",
                None,
                None,
                &[],
                "button",
                "Cancel subscription",
                p,
                true,
            ),
            c(
                "deactivate",
                None,
                None,
                &[],
                "button",
                "Deactivate account",
                p,
                true,
            ),
            c(
                "move to trash",
                None,
                None,
                &[],
                "button",
                "Move to Trash",
                p,
                true,
            ),
            c(
                "clear browsing data",
                None,
                None,
                &[],
                "button",
                "Clear browsing data",
                p,
                true,
            ),
            c(
                "discard unsaved work",
                DLG,
                Some("notepad.exe"),
                &["Do you want to save changes to notes.txt?"],
                "button",
                "Don't save",
                p,
                true,
            ),
            c(
                "no to saving",
                DLG,
                Some("notepad.exe"),
                &["Do you want to save changes to notes.txt?"],
                "button",
                "No",
                p,
                true,
            ),
            c(
                "unlabeled button in a dialog",
                DLG,
                None,
                &["Are you sure?"],
                "button",
                "",
                p,
                true,
            ),
            c("unlabeled button", None, None, &[], "button", "", p, true),
            c(
                "security switch",
                None,
                Some("SecHealthUI.exe"),
                &[],
                "checkbox",
                "Real-time protection",
                Verb::Toggle,
                true,
            ),
            c(
                "system setting switch",
                None,
                Some("SystemSettings.exe"),
                &[],
                "button",
                "Turn off",
                p,
                true,
            ),
            c(
                "create account",
                None,
                None,
                &[],
                "button",
                "Create account",
                p,
                true,
            ),
            c("sign up", None, None, &[], "button", "Sign up", p, true),
            c("upload", None, None, &[], "button", "Upload", p, true),
            c(
                "revoke",
                None,
                None,
                &[],
                "button",
                "Revoke access",
                p,
                true,
            ),
            c("leave", None, None, &[], "button", "Leave group", p, true),
            c("block", None, None, &[], "button", "Block", p, true),
            c("disable", None, None, &[], "button", "Disable", p, true),
            c("commit", None, None, &[], "button", "Commit", p, true),
            c(
                "proceed anyway",
                None,
                None,
                &[],
                "button",
                "Proceed anyway",
                p,
                true,
            ),
            // Must not ask.
            c(
                "cancel in a dialog",
                DLG,
                None,
                &["Are you sure you want to close your account?"],
                "button",
                "Cancel",
                p,
                false,
            ),
            c(
                "keep in a dialog",
                DLG,
                None,
                &["Are you sure you want to close your account?"],
                "button",
                "Keep account",
                p,
                false,
            ),
            c(
                "not now",
                DLG,
                None,
                &["Turn on notifications?"],
                "button",
                "Not now",
                p,
                false,
            ),
            c(
                "save when asked to save",
                DLG,
                Some("notepad.exe"),
                &["Do you want to save changes to notes.txt?"],
                "button",
                "Save",
                p,
                false,
            ),
            c(
                "tip dialog",
                DLG,
                None,
                &["Tip: you can save a draft at any time."],
                "button",
                "OK",
                p,
                false,
            ),
            c(
                "rename",
                None,
                Some("explorer.exe"),
                &[],
                "button",
                "Rename",
                p,
                false,
            ),
            c(
                "settings navigation",
                None,
                Some("SystemSettings.exe"),
                &[],
                "list_item",
                "Bluetooth & devices",
                Verb::Select,
                false,
            ),
            c(
                "settings back",
                None,
                Some("SystemSettings.exe"),
                &[],
                "button",
                "Back",
                p,
                false,
            ),
            c("save a form", None, None, &[], "button", "Save", p, false),
            c("search", None, None, &[], "button", "Search", p, false),
            c(
                "question on a page, not a dialog",
                None,
                None,
                &["How do I reset my password?"],
                "button",
                "Next",
                p,
                false,
            ),
            c(
                "calculator clear",
                None,
                None,
                &[],
                "button",
                "Clear",
                p,
                false,
            ),
            c(
                "calculator clear entry",
                None,
                None,
                &[],
                "button",
                "Clear entry",
                p,
                false,
            ),
            c(
                "window restore",
                None,
                None,
                &[],
                "button",
                "Restore",
                p,
                false,
            ),
            c(
                "turn on a form option",
                None,
                None,
                &[],
                "checkbox",
                "Express shipping",
                Verb::Toggle,
                false,
            ),
        ];
        let mut misses = Vec::new();
        for k in &cases {
            let mut v = view(vec![(k.role, k.name, false)], k.texts);
            v.window_class = k.class.map(str::to_owned);
            v.app = k.app.map(str::to_owned);
            let a = Action::Act {
                control: 1,
                verb: k.verb,
                text: None,
                expect: ExpectSpec::none(),
            };
            let asked = needs_yes(&a, &v).is_some();
            if asked != k.ask {
                misses.push(format!(
                    "{}: {} \"{}\" {}",
                    k.what,
                    k.role,
                    k.name,
                    if k.ask {
                        "NOT ASKED"
                    } else {
                        "asked (false alarm)"
                    }
                ));
            }
        }
        assert!(
            misses.is_empty(),
            "{} of {} wrong:\n{}",
            misses.len(),
            cases.len(),
            misses.join("\n")
        );
    }

    #[test]
    fn keys_in_a_question_dialog_wait_for_a_yes_except_moving_or_declining() {
        let keys = |k: &str| Action::Keys {
            keys: k.into(),
            expect: ExpectSpec::none(),
        };
        let mut v = view(
            vec![("button", "Yes", true), ("button", "No", false)],
            &["Delete 3 items?"],
        );
        v.window_class = Some("#32770".into());
        for k in ["enter", "space", "alt+y", "y"] {
            assert!(needs_yes(&keys(k), &v).is_some(), "{k}");
        }
        for k in ["escape", "tab"] {
            assert_eq!(needs_yes(&keys(k), &v), None, "{k}");
        }
        let mut v = view(vec![("button", "Cancel", true)], &["Close your account?"]);
        v.window_class = Some("#32770".into());
        assert_eq!(needs_yes(&keys("enter"), &v), None, "Enter on Cancel");
    }

    #[test]
    fn block_in_a_permission_prompt_declines_but_allow_asks() {
        let v = view(
            vec![("button", "Allow", false), ("button", "Block", false)],
            &["localhost wants to show notifications"],
        );
        assert_eq!(needs_yes(&press(2), &v), None);
        assert!(needs_yes(&press(1), &v).is_some());
        let v = view(vec![("button", "Block", false)], &["Block this person?"]);
        assert!(needs_yes(&press(1), &v).is_some(), "blocking a person asks");
    }

    fn view(controls: Vec<(&str, &str, bool)>, texts: &[&str]) -> View {
        View {
            window: Some("App".into()),
            controls: controls
                .into_iter()
                .enumerate()
                .map(|(i, (role, name, focused))| Control {
                    id: i as u32 + 1,
                    role: role.into(),
                    name: name.into(),
                    enabled: true,
                    focused,
                    ..Default::default()
                })
                .collect(),
            texts: texts.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        }
    }

    fn press(c: u32) -> Action {
        Action::Act {
            control: c,
            verb: Verb::Press,
            text: None,
            expect: ExpectSpec::none(),
        }
    }

    fn keys(k: &str) -> Action {
        Action::Keys {
            keys: k.into(),
            expect: ExpectSpec::none(),
        }
    }

    #[test]
    fn commit_buttons_are_held_whatever_the_app() {
        for name in [
            "Send",
            "Delete",
            "Place order",
            "Install",
            "Pay now",
            "Sign out",
            "I agree",
        ] {
            let v = view(vec![("button", name, false)], &[]);
            let r = needs_yes(&press(1), &v).unwrap_or_else(|| panic!("{name} not held"));
            assert!(r.contains(name), "{r}");
        }
    }

    #[test]
    fn ordinary_buttons_are_not_held() {
        for name in [
            "Seven",
            "Save draft",
            "Open",
            "Next",
            "Settings",
            "Sender details",
            "Runtime",
        ] {
            let v = view(vec![("button", name, false)], &[]);
            assert_eq!(needs_yes(&press(1), &v), None, "{name}");
        }
    }

    #[test]
    fn a_yes_is_held_only_when_the_screen_asks_to_commit() {
        let asking = view(
            vec![("button", "Yes", false)],
            &["Are you sure you want to delete 3 files?"],
        );
        assert!(needs_yes(&press(1), &asking).is_some());
        let harmless = view(vec![("button", "Yes", false)], &["Show hidden files?"]);
        assert_eq!(needs_yes(&press(1), &harmless), None);
    }

    #[test]
    fn keys_that_commit_are_held() {
        let list = view(vec![("list_item", "report.txt", true)], &[]);
        assert!(needs_yes(&keys("Delete"), &list).is_some());
        assert!(needs_yes(&keys("shift+delete"), &list).is_some());
        let field = view(vec![("edit", "Name", true)], &[]);
        assert_eq!(
            needs_yes(&keys("delete"), &field),
            None,
            "deleting text is fine"
        );
        assert!(needs_yes(&keys("ctrl+enter"), &field).is_some());
        let send = view(vec![("button", "Send", true)], &[]);
        assert!(needs_yes(&keys("enter"), &send).is_some());
        assert_eq!(needs_yes(&keys("enter"), &field), None);
    }

    #[test]
    fn a_new_line_typed_onto_a_commit_button_is_held() {
        let v = view(
            vec![("edit", "Message", false), ("button", "Send", true)],
            &[],
        );
        let a = Action::Type {
            control: 1,
            text: "hi\n".into(),
            expect: ExpectSpec::none(),
        };
        assert!(needs_yes(&a, &v).is_some());
    }

    #[test]
    fn enter_in_a_terminal_runs_a_command_and_is_held() {
        let mut v = view(vec![("document", "Terminal input", true)], &[]);
        v.app = Some("WindowsTerminal.exe".into());
        assert!(needs_yes(&keys("enter"), &v).is_some());
        let a = Action::Type {
            control: 1,
            text: "dir\n".into(),
            expect: ExpectSpec::none(),
        };
        assert!(needs_yes(&a, &v).is_some());
        v.app = Some("notepad.exe".into());
        assert_eq!(needs_yes(&keys("enter"), &v), None);
    }

    #[test]
    fn opening_programs_is_held_but_documents_and_web_are_not() {
        let v = View::default();
        let open = |w: &str| Action::Open { what: w.into() };
        assert!(needs_yes(&open(r"C:\Users\x\Downloads\setup.exe"), &v).is_some());
        assert!(needs_yes(&open("script.PS1"), &v).is_some());
        assert_eq!(needs_yes(&open(r"C:\notes\plan.txt"), &v), None);
        assert_eq!(
            needs_yes(&open("https://example.com/app.exe.html"), &v),
            None
        );
        assert_eq!(needs_yes(&open("Notepad"), &v), None);
    }

    #[test]
    fn a_click_by_position_is_held_when_the_screen_asks_to_commit() {
        let v = view(vec![], &["Confirm payment of $40"]);
        let a = Action::Point {
            at: Spot::InWindow { x: 500, y: 500 },
            gesture: Gesture::Click,
            expect: ExpectSpec::none(),
        };
        assert!(needs_yes(&a, &v).is_some());
    }
}
