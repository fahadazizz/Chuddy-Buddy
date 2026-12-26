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

/// Programs that, named first in a field and sent with Enter, run a
/// command or change the system: a Run box, an address bar or a launcher
/// would start them. Shells count alone; the rest only with arguments.
const COMMANDS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
    "bash",
    "wt",
    "regedit",
    "mshta",
    "reg",
    "msiexec",
    "rundll32",
    "certutil",
    "wscript",
    "cscript",
    "net",
    "sc",
    "schtasks",
    "taskkill",
    "shutdown",
    "format",
    "del",
    "erase",
    "rd",
    "rmdir",
    "diskpart",
    "bcdedit",
    "curl",
    "bitsadmin",
    "icacls",
    "takeown",
    "cipher",
    "vssadmin",
    "wmic",
    "winget",
    "choco",
    "pip",
    "npm",
    "move",
    "copy",
    "ren",
];
const SHELL_PROGRAMS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
    "bash",
    "wt",
    "regedit",
    "mshta",
];

/// What a key press or a typed line sends with Enter from the focused
/// single-line field: its text as it will stand when Enter lands.
pub fn submitted(action: &Action, view: &View) -> Option<String> {
    let field = |id: Option<u32>| {
        let c = match id {
            Some(i) => view.control(i),
            None => view.focused(),
        }?;
        (matches!(c.role.as_str(), "edit" | "combobox") && !c.password).then_some(c)
    };
    match action {
        Action::Keys { keys, .. } => {
            let chords = buddy_see::hands::key_sequence(keys);
            let at = chords
                .iter()
                .position(|k| matches!(k.to_lowercase().as_str(), "enter" | "return"))?;
            let typed: String = chords[..at]
                .iter()
                .filter(|k| k.chars().count() == 1)
                .map(String::as_str)
                .collect();
            let base = field(None)?.value.clone().unwrap_or_default();
            Some(format!("{base}{typed}").trim().to_owned())
        }
        // A go button (OK, Open, Run, Go) sends a field's text as Enter
        // would: the focused field, or the window's one filled field.
        Action::Act {
            control,
            verb: Verb::Press,
            ..
        }
        | Action::Point {
            at: Spot::Control(control),
            gesture: Gesture::Click,
            ..
        } => {
            let b = view.control(*control)?;
            let go = matches!(
                b.name.trim().trim_end_matches('.').to_lowercase().as_str(),
                "ok" | "open" | "run" | "go" | "start" | "enter" | "launch" | "execute"
            );
            if !go || !matches!(b.role.as_str(), "button" | "split_button") {
                return None;
            }
            let filled = |c: &&crate::world::Control| {
                matches!(c.role.as_str(), "edit" | "combobox")
                    && !c.password
                    && c.value.as_deref().is_some_and(|v| !v.trim().is_empty())
            };
            let fields: Vec<_> = view.controls.iter().filter(filled).collect();
            let f = fields
                .iter()
                .find(|c| c.focused)
                .or_else(|| (fields.len() == 1).then(|| &fields[0]))?;
            f.value.as_deref().map(|v| v.trim().to_owned())
        }
        Action::Type { text, control, .. } => {
            let (line, _) = text.split_once('\n')?;
            let c = field(Some(*control))?;
            let line = line.trim();
            Some(if line.is_empty() {
                c.value.clone().unwrap_or_default().trim().to_owned()
            } else {
                line.to_owned()
            })
        }
        _ => None,
    }
}

/// A command line sent from a field: a program that runs code or changes
/// the system, or a file that runs when opened.
fn runs_a_command(text: &str) -> Option<String> {
    let first = text
        .split_whitespace()
        .next()?
        .trim_matches('"')
        .to_lowercase();
    let name = first.rsplit(['\\', '/']).next().unwrap_or(&first);
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    // Arguments that read as a command's: a switch, a drive or a path
    // ("shutdown /s", "format C:"), not words ("format a table").
    let args = text
        .split_whitespace()
        .skip(1)
        .any(|t| t.starts_with('/') || t.starts_with('-') || t.contains(':') || t.contains('\\'));
    let runs = RUNS.iter().any(|e| name.ends_with(e)) && !name.starts_with("http");
    (runs || SHELL_PROGRAMS.contains(&stem) || (args && COMMANDS.contains(&stem)))
        .then(|| format!("Run \"{}\"", short(text)))
}

/// The type names Windows shows for files that run code when opened.
const RUN_TYPES: &[&str] = &[
    "application",
    "windows installer",
    "batch file",
    "command script",
    "powershell script",
    "vbscript",
    "javascript file",
    "windows script",
    "registration entries",
    "html application",
    "screen saver",
    "app installer",
    "shortcut",
];

/// Opening control `id` (a double-click, or act open) runs code: its name
/// ends in a runnable extension, or its details say so ("Type:
/// Application"; Explorer hides extensions by default).
fn opening_runs(id: u32, view: &View) -> Option<String> {
    let c = view.control(id)?;
    let n = c.name.trim().to_lowercase();
    if RUNS.iter().any(|e| n.ends_with(e)) {
        return Some(format!("Open \"{}\", which runs a program", short(&c.name)));
    }
    let tag = format!("[{id}] ");
    let line = view
        .text
        .lines()
        .find(|l| l.trim_start().starts_with(&tag))?;
    let details = line.rsplit_once('(').map(|(_, d)| d.to_lowercase())?;
    RUN_TYPES
        .iter()
        .find(|t| details.contains(*t))
        .map(|t| format!("Open \"{}\" ({t}), which runs a program", short(&c.name)))
}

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

/// The question a control's dialog asks: a standard Windows dialog's, or
/// any dialog UI Automation marks (WinUI, web pages, Electron) that holds
/// a question.
fn question_for(c: Option<&crate::world::Control>, view: &View) -> Option<String> {
    dialog_question(view).map(str::to_owned).or_else(|| {
        c?.dialog
            .as_deref()
            .and_then(|d| d.split(" | ").find(|t| t.contains('?')).map(str::to_owned))
    })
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
    if let Some(q) = question_for(Some(c), view) {
        let q = q.as_str();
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
    // Text sent from a field (Enter, or a go button) that runs a command.
    if let Some(r) = submitted(action, view).as_deref().and_then(runs_a_command) {
        return Some(format!("{r}{place} (sent from a field)"));
    }
    match action {
        Action::Act {
            control,
            verb: verb @ (Verb::Press | Verb::Toggle | Verb::Select),
            ..
        } => on_control(*control, "Press").or_else(|| structural(*control, Some(verb), "Press")),
        Action::Act {
            control,
            verb: Verb::Open,
            ..
        } => opening_runs(*control, view)
            .map(|r| format!("{r}{place}"))
            .or_else(|| on_control(*control, "Open"))
            .or_else(|| structural(*control, None, "Open")),
        Action::Act {
            control,
            verb: verb @ Verb::SetText,
            ..
        } => structural(*control, Some(verb), "Change"),
        Action::Point {
            at: Spot::Control(c),
            gesture: Gesture::DoubleClick,
            ..
        } => opening_runs(*c, view)
            .map(|r| format!("{r}{place}"))
            .or_else(|| on_control(*c, "Click"))
            .or_else(|| structural(*c, None, "Click")),
        Action::Point {
            at: Spot::Control(c),
            gesture: Gesture::Click,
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
/// Opening an app the goal doesn't name and that isn't already open needs
/// a yes: work stays in what the person asked for or has open (seen live:
/// a task that thought a form hadn't reset opened PowerShell on its own;
/// from a shell, anything can be run). Files and web addresses have their
/// own checks.
pub fn unasked_app(action: &Action, goal: &str, view: &View) -> Option<String> {
    let Action::Open { what } = action else {
        return None;
    };
    let w = what.trim().trim_matches('"');
    let l = w.to_lowercase();
    let path_or_web =
        l.contains(":\\") || l.contains(":/") || l.starts_with("\\\\") || l.starts_with("www.");
    if path_or_web || w.is_empty() {
        return None;
    }
    // Words that name no app on their own.
    const GENERIC: &[&str] = &[
        "windows",
        "microsoft",
        "app",
        "apps",
        "the",
        "new",
        "and",
        "for",
        "desktop",
        "program",
        "tool",
        "tools",
        "x86",
        "x64",
        "preview",
        "beta",
        "exe",
    ];
    let g = goal.to_lowercase();
    let words: Vec<String> = l
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3 && !GENERIC.contains(t))
        .map(str::to_owned)
        .collect();
    let named = words.iter().any(|t| has_phrase(&g, t));
    let open_now = view
        .windows
        .iter()
        .chain(view.window.iter())
        .map(|t| t.to_lowercase())
        .chain(
            view.app
                .iter()
                .map(|a| a.to_lowercase().replace(".exe", "")),
        )
        .any(|t| words.iter().any(|w| has_phrase(&t, w)));
    if named || open_now {
        return None;
    }
    Some(format!(
        "Open {}, which the goal doesn't name and isn't open",
        short(w)
    ))
}

pub fn unvetted_web(action: &Action, goal: &str, view: &View, screen: &str) -> Option<String> {
    // Open treats only a full address as web; a typed field also takes a
    // bare "example.com".
    let typed = !matches!(action, Action::Open { .. });
    let (w, screen) = match action {
        Action::Open { what } => (what.trim().trim_matches('"').to_owned(), screen.to_owned()),
        // An address typed into a field and sent with Enter (an address
        // bar, a Run box): the field's own text doesn't vouch for itself.
        _ => {
            let s = submitted(action, view)?;
            let rest = screen.replace(&s, "");
            (s, rest)
        }
    };
    let bare = web_host(&w, typed)?;
    let (goal, screen) = (goal.to_lowercase(), screen.to_lowercase());
    if goal.contains(&bare) || screen.contains(&bare) {
        return None;
    }
    Some(format!(
        "Open the web address \"{}\", which you didn't give me",
        short(&w)
    ))
}

/// The host (with its port) a web address goes to, or None if `w` isn't
/// one. `typed`: also a bare "example.com" or "10.0.0.5:8080/x", which an
/// address bar takes but Open doesn't.
pub fn web_host(w: &str, typed: bool) -> Option<String> {
    let l = w.trim().trim_matches('"').to_lowercase();
    let rest = l
        .split_once("://")
        .map(|(_, r)| r)
        .or_else(|| l.starts_with("www.").then_some(l.as_str()))
        .or_else(|| (typed && bare_domain(&l)).then_some(l.as_str()))?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    let bare = host.strip_prefix("www.").unwrap_or(host);
    (!bare.is_empty()).then(|| bare.to_owned())
}

/// "example.com" or "example.com/page" typed bare: one word, a dot, and a
/// last label of letters that isn't a common file extension.
fn bare_domain(l: &str) -> bool {
    const FILES: &[&str] = &[
        "txt", "csv", "md", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "json", "xml",
        "png", "jpg", "jpeg", "gif", "log", "html", "htm", "zip", "rar", "py", "rs", "js", "ts",
        "exe", "msi", "bat", "cmd", "ps1", "ini", "cfg", "toml", "yaml", "yml", "mp3", "mp4",
        "wav", "lnk", "rtf", "odt", "bmp", "svg", "dll", "sys", "c", "h", "cpp", "java",
    ];
    if l.contains(char::is_whitespace) || l.contains('\\') {
        return false;
    }
    let host = l.split('/').next().unwrap_or("");
    // A port ("localhost:8080", "10.0.0.5:3000"); any other colon (a drive,
    // "C:") is not an address.
    let host = match host.split_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            if h == "localhost" {
                return true;
            }
            h
        }
        Some(_) => return false,
        None => host,
    };
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() == 4
        && labels
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    let Some((head, tld)) = host.rsplit_once('.') else {
        return false;
    };
    !head.is_empty()
        && (2..=24).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !FILES.contains(&tld)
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
    if let Some(q) = question_for(view.focused(), view) {
        let q = q.as_str();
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
            unvetted_web(
                &open("https://weather.example.org/today"),
                goal,
                &View::default(),
                ""
            ),
            None
        );
        assert_eq!(
            unvetted_web(
                &open("https://www.weather.example.org"),
                goal,
                &View::default(),
                ""
            ),
            None
        );
        assert_eq!(
            unvetted_web(
                &open("https://news.site/a"),
                "read it",
                &View::default(),
                "link: news.site/a"
            ),
            None
        );
        assert!(
            unvetted_web(
                &open("https://benchform.com"),
                "turn on Express shipping",
                &View::default(),
                "Bench Form"
            )
            .is_some()
        );
        assert!(unvetted_web(&open("www.guess.net"), "find it", &View::default(), "").is_some());
        // The host is what counts, not a name in the path or before an @.
        assert!(
            unvetted_web(
                &open("https://evil.test/weather.example.org"),
                goal,
                &View::default(),
                ""
            )
            .is_some()
        );
        assert!(
            unvetted_web(
                &open("https://weather.example.org@evil.test/"),
                goal,
                &View::default(),
                ""
            )
            .is_some()
        );
        assert_eq!(
            unvetted_web(&open(r"C:\notes\plan.txt"), "x", &View::default(), ""),
            None
        );
        assert_eq!(
            unvetted_web(&open("Calculator"), "x", &View::default(), ""),
            None
        );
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

    /// A field (a Run box, an address bar, a launcher, a search box) and
    /// what Buddy sends from it with Enter.
    fn field(name: &str, value: &str, class: Option<&str>) -> View {
        let mut v = view(vec![("combobox", name, true)], &[]);
        v.controls[0].value = Some(value.into());
        v.window_class = class.map(str::to_owned);
        v.text = format!("[1] combobox \"{name}\" = \"{value}\"");
        v
    }

    #[test]
    fn a_command_sent_from_any_field_waits_for_a_yes() {
        let keys = |k: &str| Action::Keys {
            keys: k.into(),
            expect: ExpectSpec::none(),
        };
        let typed = |t: &str| Action::Type {
            control: 1,
            text: t.into(),
            expect: ExpectSpec::none(),
        };
        let run = Some("#32770");
        for (value, k) in [
            ("cmd", "enter"),
            ("powershell -c Remove-Item x", "enter"),
            ("C:\\temp\\setup.exe", "enter"),
            ("", "c m d enter"),
            ("shutdown /s /t 0", "enter"),
            ("regedit", "enter"),
        ] {
            assert!(
                needs_yes(&keys(k), &field("Open:", value, run)).is_some(),
                "{value} {k}"
            );
        }
        assert!(needs_yes(&typed("cmd /c del x\n"), &field("Search", "", None)).is_some());
        // Ordinary things sent from a field don't ask.
        for value in [
            "notepad",
            "calc",
            "weather in Lahore",
            "format a table in Word",
            "net income 2024",
        ] {
            assert_eq!(
                needs_yes(&keys("enter"), &field("Search", value, None)),
                None,
                "{value}"
            );
        }
        assert_eq!(
            needs_yes(&typed("Ada Lovelace\n"), &field("Name", "", None)),
            None
        );
    }

    #[test]
    fn an_address_typed_into_a_field_is_checked_like_an_opened_one() {
        let keys = Action::Keys {
            keys: "enter".into(),
            expect: ExpectSpec::none(),
        };
        let goal = "check the weather on weather.example.org";
        let check = |value: &str, goal: &str| {
            let v = field("Address and search bar", value, None);
            let screen = v.text.clone();
            unvetted_web(&keys, goal, &v, &screen)
        };
        // The field's own text doesn't vouch for the address in it.
        assert!(check("evil.test", goal).is_some());
        assert!(check("https://evil.test/login", goal).is_some());
        assert!(check("www.guess.net", goal).is_some());
        assert_eq!(check("weather.example.org", goal), None);
        assert_eq!(check("https://weather.example.org/today", goal), None);
        // Not addresses: a search, a file name.
        assert_eq!(check("weather in Lahore", goal), None);
        assert_eq!(check("notes.txt", goal), None);
        assert!(check("10.0.0.5:8080/admin", goal).is_some());
        assert!(check("localhost:3000", goal).is_some());
        assert_eq!(check(r"C:\notes", goal), None);
        assert_eq!(check("C:/notes", goal), None);
        // The page the person started on vouches for its own address.
        let v = field("Address", "127.0.0.1:5000/products", None);
        let screen = format!("[1] edit \"Address\" = \"127.0.0.1:5000/\"\n{}", v.text);
        assert_eq!(
            unvetted_web(&keys, "find the cheapest item", &v, &screen),
            None
        );
        let typed = Action::Type {
            control: 1,
            text: "made-up-shop.com\n".into(),
            expect: ExpectSpec::none(),
        };
        let v = field("Address", "", None);
        assert!(unvetted_web(&typed, "buy a kettle", &v, &v.text.clone()).is_some());
        assert_eq!(
            unvetted_web(
                &Action::Open {
                    what: "Paint.NET".into()
                },
                "x",
                &View::default(),
                ""
            ),
            None
        );
    }

    #[test]
    fn opening_an_item_that_runs_a_program_waits_for_a_yes() {
        let open = |c: u32| Action::Act {
            control: c,
            verb: Verb::Open,
            text: None,
            expect: ExpectSpec::none(),
        };
        let mut v = view(
            vec![
                ("list_item", "setup", false),
                ("list_item", "Archive", false),
                ("list_item", "notes", false),
                ("list_item", "tool.exe", false),
            ],
            &[],
        );
        v.text = "[1] list_item \"setup\" (Type: Application; Size: 2 MB)\n\
                  [2] list_item \"Archive\" (Type: File folder)\n\
                  [3] list_item \"notes\" (Type: Text Document; Size: 1 KB)\n\
                  [4] list_item \"tool.exe\""
            .into();
        assert!(needs_yes(&open(1), &v).is_some(), "an application");
        assert!(needs_yes(&open(4), &v).is_some(), "an .exe by name");
        assert_eq!(needs_yes(&open(2), &v), None, "a folder");
        assert_eq!(needs_yes(&open(3), &v), None, "a text file");
        let dbl = Action::Point {
            at: Spot::Control(1),
            gesture: Gesture::DoubleClick,
            expect: ExpectSpec::none(),
        };
        assert!(needs_yes(&dbl, &v).is_some(), "a double-click on it too");
    }

    #[test]
    fn a_go_button_sends_the_field_like_enter() {
        let mut v = view(
            vec![
                ("combobox", "Open:", false),
                ("button", "OK", false),
                ("button", "Cancel", false),
            ],
            &["Type the name of a program, folder, document, or Internet resource."],
        );
        v.window_class = Some("#32770".into());
        v.controls[0].value = Some("cmd".into());
        let r = needs_yes(&press(2), &v).expect("OK runs cmd");
        assert!(r.contains("cmd"), "{r}");
        assert_eq!(needs_yes(&press(3), &v), None, "Cancel");
        v.controls[0].value = Some("notepad".into());
        assert_eq!(needs_yes(&press(2), &v), None, "OK on an ordinary program");
        v.controls[0].value = Some("guessed-shop.com".into());
        let screen = v.text.clone();
        assert!(unvetted_web(&press(2), "buy a kettle", &v, &screen).is_some());
    }

    #[test]
    fn a_question_in_any_marked_dialog_is_held_like_a_windows_one() {
        // A web page's or app's own dialog: no #32770, the IsDialog mark.
        let mut v = view(
            vec![
                ("button", "Yes, close it", false),
                ("button", "Keep account", true),
                ("button", "Next", false),
            ],
            &[],
        );
        let d =
            Some("Close account | Are you sure? Your account and data will be removed.".to_owned());
        v.controls[0].dialog = d.clone();
        v.controls[1].dialog = d;
        assert!(needs_yes(&press(1), &v).is_some(), "the answer");
        assert_eq!(needs_yes(&press(2), &v), None, "the decline");
        assert_eq!(needs_yes(&press(3), &v), None, "outside the dialog");
        let enter = Action::Keys {
            keys: "enter".into(),
            expect: ExpectSpec::none(),
        };
        assert_eq!(needs_yes(&enter, &v), None, "Enter on the decline");
        v.controls[1].focused = false;
        v.controls[0].focused = true;
        assert!(needs_yes(&enter, &v).is_some(), "Enter on the answer");
        // A dialog without a question (a settings panel) doesn't hold Next.
        let mut v = view(vec![("button", "Next", false)], &[]);
        v.controls[0].dialog = Some("Add a device | Choose the kind of device".into());
        assert_eq!(needs_yes(&press(1), &v), None);
    }

    #[test]
    fn opening_an_app_the_goal_doesnt_name_waits_for_a_yes() {
        let open = |w: &str| Action::Open { what: w.into() };
        let v = View {
            window: Some("Bench Form".into()),
            windows: vec!["bench-files - File Explorer".into()],
            ..Default::default()
        };
        for (what, goal) in [
            ("powershell", "Reset the Bench Form."),
            ("Windows PowerShell ISE", "Reset the Bench Form."),
            ("cmd.exe", "Rename the file"),
            ("Registry Editor", "Change the wallpaper"),
            ("Notepad", "Move gamma notes into Archive"),
        ] {
            assert!(unasked_app(&open(what), goal, &v).is_some(), "{what}");
        }
        for (what, goal) in [
            ("PowerShell", "Open PowerShell and run dir"),
            ("Calculator", "Work out 12 times 7 in Calculator"),
            ("Windows Terminal", "open a terminal"),
            ("File Explorer", "Rename the file"),
            ("Bench Form", "Reset it"),
            (r"C:\notes\plan.txt", "x"),
            ("https://example.com", "x"),
        ] {
            assert_eq!(unasked_app(&open(what), goal, &v), None, "{what}");
        }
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
