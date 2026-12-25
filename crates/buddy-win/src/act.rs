//! Buddy's hands, semantic part: actions through UI Automation patterns on
//! the very element a look reported. No cursor and no keyboard: Windows asks
//! the app itself to press, toggle, select, expand or set the value.
//!
//! Every action:
//! 1. finds the live element of the snapshot the look came from (a restarted
//!    worker or an old look is refused as stale: never a guess);
//! 2. re-reads it fresh, in one round trip, and refuses if it is gone, now a
//!    different control, or disabled;
//! 3. acts through the first pattern that fits the verb;
//! 4. reads the element back until the effect shows or the wait ends, and says
//!    which: Confirmed, NotConfirmed, or NoReadBack for a press, whose effect
//!    is elsewhere (a dialog, a page) and is judged by comparing looks.
//!
//! Nothing here retries an action: a press or a typed value that did not
//! show its effect is reported, and the caller decides.

use std::time::{Duration, Instant};

use buddy_core::Role;
use serde::Serialize;
use windows::Win32::UI::Accessibility::*;
use windows::core::BSTR;

use crate::uia::{MAX_VALUE_CHARS, PROPERTIES, UiNode, Uia, clip, node};
use crate::worker::WorkerError;

/// What to do to an element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Verb {
    /// What pressing it means for this control: invoke a button, toggle a
    /// check box, select a list item, open or close a menu.
    Press,
    Toggle,
    SetChecked(bool),
    Select,
    /// What a double-click does to an item: a folder or a file opens, a
    /// mail opens. On something with no such action (a tree node, a menu),
    /// it expands.
    Open,
    Expand,
    Collapse,
    /// Replaces the whole value. Never into password fields.
    SetText(String),
    ScrollIntoView,
    Focus,
}

impl Verb {
    fn as_str(&self) -> &'static str {
        match self {
            Verb::Press => "be pressed",
            Verb::Toggle | Verb::SetChecked(_) => "be toggled",
            Verb::Select => "be selected",
            Verb::Open => "be opened",
            Verb::Expand => "be expanded",
            Verb::Collapse => "be collapsed",
            Verb::SetText(_) => "take text",
            Verb::ScrollIntoView => "be scrolled into view",
            Verb::Focus => "take the focus",
        }
    }
}

/// The UI Automation pattern that carried the action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Method {
    Invoke,
    Toggle,
    SelectionItem,
    ExpandCollapse,
    Value,
    ScrollItem,
    SetFocus,
    /// The control's accessible default action, for controls with no
    /// specific pattern (older apps).
    DefaultAction,
    /// Keys sent to the verified focus (input.rs).
    Keyboard,
    /// A gesture with the person's cursor, borrowed and put back
    /// (pointer.rs).
    Pointer,
    /// A touch gesture through Windows' synthetic touch input (touch.rs).
    Touch,
    /// A classic push button's own click message, posted to it (see
    /// `classic_push_button`).
    ButtonClick,
}

/// What reading the element back after the action showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Check {
    /// The element shows the effect, e.g. "now on".
    Confirmed(String),
    /// The element does not show the effect within the wait, e.g. "still off".
    NotConfirmed(String),
    /// A press: the element has no state that shows its effect.
    NoReadBack,
    /// The app did not answer while acting (a press that opened a modal
    /// dialog can do this): the action may or may not have happened.
    Unclear(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Done {
    pub method: Method,
    pub check: Check,
    #[serde(skip)]
    pub took: Duration,
}

/// Why an action was not attempted. In plain words: the caller (and the
/// model) can act on each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
pub enum Refusal {
    #[error("that look is too old to act on; look again")]
    Stale,
    #[error("the control is gone")]
    Gone,
    #[error("the control changed since the look: it was {was}, now it is {now}")]
    Changed { was: String, now: String },
    #[error("the control is disabled")]
    Disabled,
    #[error("Buddy never types into a password field")]
    Password,
    #[error("the field is read-only")]
    ReadOnly,
    #[error("this control can't {verb}")]
    Unsupported { verb: &'static str },
    #[error("the app is not responding")]
    NotResponding,
    #[error("Windows denies access to this app (it may run as administrator)")]
    Denied,
    #[error("the window could not be brought to the front")]
    NotInFront,
    /// Windows does not let a normal program take the front from a window
    /// that runs as administrator.
    #[error(
        "{window:?} runs as administrator and is in front; Windows doesn't let Buddy switch away \
         from it. Switch yourself, or let Buddy work as administrator"
    )]
    AdminInFront { window: String },
    #[error("the focus is not on the control, so typing would go elsewhere")]
    FocusElsewhere,
}

#[derive(Debug, thiserror::Error)]
pub enum ActError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("the action failed: {0}")]
    Failed(windows::core::Error),
}

/// Longest wait for an element to show an action's effect.
const READ_BACK: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(25);

/// The pause before read-back number `n`: short at first, since most apps
/// update within a few ms (Chromium's toggle: one 25 ms poll was most of
/// the 31 ms an action took), then `POLL`, so a slow app is not hammered.
fn pause(n: u32) -> Duration {
    Duration::from_millis(2u64 << n.min(4)).min(POLL)
}
/// Re-check, action and read-back, each bounded by UI Automation's own
/// timeouts (1.5 s to connect, 2.5 s per request), plus the read-back wait.
pub(crate) const ACT_TIMEOUT: Duration = Duration::from_secs(8);

/// The cache request for one element's full state, fetched in one round trip.
pub(crate) fn state_cache(
    automation: &IUIAutomation,
) -> windows::core::Result<IUIAutomationCacheRequest> {
    // SAFETY: builds a cache request on a live UIA object.
    unsafe {
        let c = automation.CreateCacheRequest()?;
        for p in PROPERTIES {
            c.AddProperty(p)?;
        }
        for p in [
            UIA_ValueValuePropertyId,
            UIA_ValueIsReadOnlyPropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_IsLegacyIAccessiblePatternAvailablePropertyId,
            UIA_IsScrollItemPatternAvailablePropertyId,
        ] {
            c.AddProperty(p)?;
        }
        c.SetTreeScope(TreeScope_Element)?;
        c.SetAutomationElementMode(AutomationElementMode_Full)?;
        Ok(c)
    }
}

/// An element as it is right now.
struct Fresh {
    node: UiNode,
    toggle: Option<i32>,
    expand: Option<i32>,
    selected: Option<bool>,
    default_action: bool,
    scroll_item: bool,
}

fn cached_i32(e: &IUIAutomationElement, p: UIA_PROPERTY_ID) -> Option<i32> {
    // SAFETY: reads a property that is in the cache request.
    unsafe { e.GetCachedPropertyValue(p) }
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
}

fn cached_bool(e: &IUIAutomationElement, p: UIA_PROPERTY_ID) -> Option<bool> {
    // SAFETY: as above.
    unsafe { e.GetCachedPropertyValue(p) }
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
}

fn fresh(uia: &Uia, e: &IUIAutomationElement) -> windows::core::Result<Fresh> {
    // SAFETY: one live request for one element's properties.
    let c = unsafe { e.BuildUpdatedCache(&uia.state_cache)? };
    let node = node(&c, None, 0);
    Ok(Fresh {
        toggle: node
            .actions
            .toggle
            .then(|| cached_i32(&c, UIA_ToggleToggleStatePropertyId))
            .flatten(),
        expand: node
            .actions
            .expand
            .then(|| cached_i32(&c, UIA_ExpandCollapseExpandCollapseStatePropertyId))
            .flatten(),
        selected: node
            .actions
            .select
            .then(|| cached_bool(&c, UIA_SelectionItemIsSelectedPropertyId))
            .flatten(),
        default_action: cached_bool(&c, UIA_IsLegacyIAccessiblePatternAvailablePropertyId)
            .unwrap_or(false),
        scroll_item: cached_bool(&c, UIA_IsScrollItemPatternAvailablePropertyId).unwrap_or(false),
        node,
    })
}

/// UI Automation's own error codes (UIAutomationCoreApi.h) as refusals.
fn classify(e: windows::core::Error) -> ActError {
    match e.code().0 as u32 {
        0x8004_0201 => Refusal::Gone.into(),
        0x8013_1505 => Refusal::NotResponding.into(),
        0x8004_0200 => Refusal::Disabled.into(),
        0x8004_0204 => Refusal::Unsupported { verb: "do that" }.into(),
        0x8007_0005 => Refusal::Denied.into(),
        _ => ActError::Failed(e),
    }
}

fn describe(role: Role, name: &str) -> String {
    format!("{} {name:?}", role.as_str())
}

fn toggle_word(state: Option<i32>) -> &'static str {
    match state {
        Some(0) => "off",
        Some(1) => "on",
        Some(2) => "mixed",
        _ => "unknown",
    }
}

fn expand_word(state: Option<i32>) -> &'static str {
    match state {
        Some(0) => "collapsed",
        Some(1) => "expanded",
        Some(2) => "partly expanded",
        Some(3) => "a leaf (nothing to expand)",
        _ => "unknown",
    }
}

/// Reads the element until `done` holds or the wait ends; the last state read.
/// An element that vanished after the action gives None.
fn read_back(
    uia: &Uia,
    e: &IUIAutomationElement,
    done: impl Fn(&Fresh) -> bool,
) -> Option<(Fresh, bool)> {
    let until = Instant::now() + READ_BACK;
    let mut n = 0;
    loop {
        let now = fresh(uia, e).ok()?;
        if done(&now) {
            return Some((now, true));
        }
        if Instant::now() >= until {
            return Some((now, false));
        }
        std::thread::sleep(pause(n));
        n += 1;
    }
}

/// Runs one pattern call. A timeout means the app stopped answering while
/// acting: the action may have happened, so it is reported, never retried.
/// A classic push button: a control with its own window of the BUTTON
/// class and a push style, as in Win32 and WinForms apps. Invoke on these
/// runs the button's click inside the automation call, so a click that
/// opens a modal box ("Are you sure?") blocks the call, and every later
/// automation call into the app, until the box is closed (seen live: Buddy
/// could neither see nor answer the box). Posting the button its own click
/// message runs the click from the app's message loop, as a real click
/// would. WPF, UWP and browser buttons have no window of their own and
/// press asynchronously already.
fn classic_push_button(e: &IUIAutomationElement) -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetClassNameW, GetWindowLongW};
    // SAFETY: a property read on a live element.
    let h = unsafe { e.CurrentNativeWindowHandle() }.ok()?;
    if h.0.is_null() {
        return None;
    }
    let hwnd = HWND(h.0);
    let mut buf = [0u16; 128];
    // SAFETY: the buffer outlives the call.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]).to_lowercase();
    if class != "button" && !class.contains(".button.") {
        return None;
    }
    // SAFETY: reading a window's style.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    // The push kinds: BS_PUSHBUTTON, BS_DEFPUSHBUTTON, BS_PUSHBOX,
    // BS_OWNERDRAW (WinForms draws its own buttons), BS_SPLITBUTTON,
    // BS_DEFSPLITBUTTON, BS_COMMANDLINK, BS_DEFCOMMANDLINK. Not check
    // boxes, radio buttons or group boxes.
    matches!(style & 0xF, 0x0 | 0x1 | 0xA | 0xB | 0xC | 0xD | 0xE | 0xF).then_some(hwnd)
}

fn call(f: impl FnOnce() -> windows::core::Result<()>) -> Result<Option<Check>, ActError> {
    match f() {
        Ok(()) => Ok(None),
        Err(e) if e.code().0 as u32 == 0x8013_1505 => Ok(Some(Check::Unclear(
            "the app stopped answering while acting; check whether it happened".into(),
        ))),
        Err(e) => Err(classify(e)),
    }
}

pub(crate) fn act(uia: &mut Uia, tree: u64, node: u32, verb: &Verb) -> Result<Done, ActError> {
    let started = Instant::now();
    let held = uia
        .held
        .iter()
        .find(|h| h.id == tree)
        .ok_or(Refusal::Stale)?;
    let i = node as usize;
    let e = held.elements.get(i).ok_or(Refusal::Stale)?.clone();
    let (was_role, was_name) = held.seen.get(i).ok_or(Refusal::Stale)?.clone();

    let before = fresh(uia, &e).map_err(classify)?;
    if before.node.role != was_role || before.node.name != was_name {
        return Err(Refusal::Changed {
            was: describe(was_role, &was_name),
            now: describe(before.node.role, &before.node.name),
        }
        .into());
    }
    if !before.node.enabled {
        return Err(Refusal::Disabled.into());
    }
    let (method, check) = run(uia, &e, &before, verb)?;
    Ok(Done {
        method,
        check,
        took: started.elapsed(),
    })
}

fn unsupported(verb: &Verb) -> ActError {
    Refusal::Unsupported {
        verb: verb.as_str(),
    }
    .into()
}

fn pattern<T: windows::core::Interface>(
    e: &IUIAutomationElement,
    id: UIA_PATTERN_ID,
) -> Result<T, ActError> {
    // SAFETY: asks a live element for one of its patterns.
    unsafe { e.GetCurrentPatternAs::<T>(id) }.map_err(classify)
}

fn run(
    uia: &Uia,
    e: &IUIAutomationElement,
    before: &Fresh,
    verb: &Verb,
) -> Result<(Method, Check), ActError> {
    let a = before.node.actions;
    match verb {
        Verb::Press => {
            // An item in a list, tree, table or tab strip: a click selects
            // it. Its Invoke is the double-click (a file opens in its app;
            // seen live), so it is not what pressing it means.
            if a.select
                && matches!(
                    before.node.role,
                    Role::ListItem | Role::TreeItem | Role::DataItem | Role::TabItem
                )
            {
                run(uia, e, before, &Verb::Select)
            } else if a.invoke
                && before.node.role == Role::Button
                && let Some(hwnd) = classic_push_button(e)
            {
                use windows::Win32::Foundation::{LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                const BM_CLICK: u32 = 0x00F5;
                // SAFETY: posting a message to a live window handle.
                unsafe { PostMessageW(Some(hwnd), BM_CLICK, WPARAM(0), LPARAM(0)) }
                    .map_err(classify)?;
                Ok((Method::ButtonClick, Check::NoReadBack))
            } else if a.invoke {
                let p: IUIAutomationInvokePattern = pattern(e, UIA_InvokePatternId)?;
                // SAFETY: live pattern call.
                let check = call(|| unsafe { p.Invoke() })?.unwrap_or(Check::NoReadBack);
                Ok((Method::Invoke, check))
            } else if a.toggle {
                run(uia, e, before, &Verb::Toggle)
            } else if a.select {
                run(uia, e, before, &Verb::Select)
            } else if a.expand {
                let next = if before.expand == Some(1) {
                    Verb::Collapse
                } else {
                    Verb::Expand
                };
                run(uia, e, before, &next)
            } else if before.default_action {
                let p: IUIAutomationLegacyIAccessiblePattern =
                    pattern(e, UIA_LegacyIAccessiblePatternId)?;
                // SAFETY: live pattern call.
                let check = call(|| unsafe { p.DoDefaultAction() })?.unwrap_or(Check::NoReadBack);
                Ok((Method::DefaultAction, check))
            } else {
                Err(unsupported(verb))
            }
        }
        Verb::Toggle => {
            if !a.toggle {
                return Err(unsupported(verb));
            }
            let was = before.toggle;
            let p: IUIAutomationTogglePattern = pattern(e, UIA_TogglePatternId)?;
            // SAFETY: live pattern call.
            if let Some(c) = call(|| unsafe { p.Toggle() })? {
                return Ok((Method::Toggle, c));
            }
            Ok((
                Method::Toggle,
                state_check(
                    read_back(uia, e, |f| f.toggle != was),
                    |f| format!("now {}", toggle_word(f.toggle)),
                    || format!("still {}", toggle_word(was)),
                ),
            ))
        }
        Verb::SetChecked(want) => {
            if !a.toggle {
                return Err(unsupported(verb));
            }
            let want = i32::from(*want);
            if before.toggle == Some(want) {
                return Ok((
                    Method::Toggle,
                    Check::Confirmed(format!("already {}", toggle_word(Some(want)))),
                ));
            }
            let p: IUIAutomationTogglePattern = pattern(e, UIA_TogglePatternId)?;
            // A three-state box may pass through "mixed": at most two toggles.
            let mut last = before.toggle;
            for _ in 0..2 {
                // SAFETY: live pattern call.
                if let Some(c) = call(|| unsafe { p.Toggle() })? {
                    return Ok((Method::Toggle, c));
                }
                match read_back(uia, e, |f| f.toggle != last) {
                    Some((f, true)) if f.toggle == Some(want) => {
                        return Ok((
                            Method::Toggle,
                            Check::Confirmed(format!("now {}", toggle_word(f.toggle))),
                        ));
                    }
                    Some((f, true)) => last = f.toggle,
                    Some((f, false)) => {
                        return Ok((
                            Method::Toggle,
                            Check::NotConfirmed(format!("still {}", toggle_word(f.toggle))),
                        ));
                    }
                    None => return Ok((Method::Toggle, gone_after())),
                }
            }
            Ok((
                Method::Toggle,
                Check::NotConfirmed(format!("ended {}", toggle_word(last))),
            ))
        }
        Verb::Select => {
            if !a.select {
                return Err(unsupported(verb));
            }
            if before.selected == Some(true) {
                return Ok((
                    Method::SelectionItem,
                    Check::Confirmed("already selected".into()),
                ));
            }
            let p: IUIAutomationSelectionItemPattern = pattern(e, UIA_SelectionItemPatternId)?;
            // SAFETY: live pattern call.
            if let Some(c) = call(|| unsafe { p.Select() })? {
                return Ok((Method::SelectionItem, c));
            }
            Ok((
                Method::SelectionItem,
                state_check(
                    read_back(uia, e, |f| f.selected == Some(true)),
                    |_| "selected".into(),
                    || "not selected".into(),
                ),
            ))
        }
        Verb::Open => {
            if a.invoke {
                let p: IUIAutomationInvokePattern = pattern(e, UIA_InvokePatternId)?;
                // SAFETY: live pattern call.
                let check = call(|| unsafe { p.Invoke() })?.unwrap_or(Check::NoReadBack);
                Ok((Method::Invoke, check))
            } else if a.expand {
                run(uia, e, before, &Verb::Expand)
            } else if before.default_action {
                let p: IUIAutomationLegacyIAccessiblePattern =
                    pattern(e, UIA_LegacyIAccessiblePatternId)?;
                // SAFETY: live pattern call.
                let check = call(|| unsafe { p.DoDefaultAction() })?.unwrap_or(Check::NoReadBack);
                Ok((Method::DefaultAction, check))
            } else {
                Err(unsupported(verb))
            }
        }
        Verb::Expand | Verb::Collapse => {
            if !a.expand {
                return Err(unsupported(verb));
            }
            let want = if *verb == Verb::Expand { 1 } else { 0 };
            if before.expand == Some(want) {
                return Ok((
                    Method::ExpandCollapse,
                    Check::Confirmed(format!("already {}", expand_word(Some(want)))),
                ));
            }
            let p: IUIAutomationExpandCollapsePattern = pattern(e, UIA_ExpandCollapsePatternId)?;
            let c = if want == 1 {
                // SAFETY: live pattern call.
                call(|| unsafe { p.Expand() })?
            } else {
                // SAFETY: live pattern call.
                call(|| unsafe { p.Collapse() })?
            };
            if let Some(c) = c {
                return Ok((Method::ExpandCollapse, c));
            }
            Ok((
                Method::ExpandCollapse,
                state_check(
                    read_back(uia, e, |f| f.expand == Some(want)),
                    |f| format!("now {}", expand_word(f.expand)),
                    || format!("still {}", expand_word(before.expand)),
                ),
            ))
        }
        Verb::SetText(text) => {
            if before.node.password {
                return Err(Refusal::Password.into());
            }
            if !a.value {
                return Err(unsupported(verb));
            }
            if before.node.read_only {
                return Err(Refusal::ReadOnly.into());
            }
            let p: IUIAutomationValuePattern = pattern(e, UIA_ValuePatternId)?;
            let bstr = BSTR::from(text.as_str());
            // SAFETY: live pattern call.
            if let Some(c) = call(|| unsafe { p.SetValue(&bstr) })? {
                return Ok((Method::Value, c));
            }
            let want = clip(text.clone(), MAX_VALUE_CHARS);
            Ok((
                Method::Value,
                match read_back(uia, e, |f| f.node.value.as_deref() == Some(&want)) {
                    Some((_, true)) => Check::Confirmed("reads back as set".into()),
                    Some((f, false)) => {
                        Check::NotConfirmed(format!("reads {:?}", f.node.value.unwrap_or_default()))
                    }
                    None => gone_after(),
                },
            ))
        }
        Verb::ScrollIntoView => {
            if !before.scroll_item {
                return Err(unsupported(verb));
            }
            let p: IUIAutomationScrollItemPattern = pattern(e, UIA_ScrollItemPatternId)?;
            // SAFETY: live pattern call.
            if let Some(c) = call(|| unsafe { p.ScrollIntoView() })? {
                return Ok((Method::ScrollItem, c));
            }
            Ok((
                Method::ScrollItem,
                state_check(
                    read_back(uia, e, |f| !f.node.offscreen),
                    |_| "on screen".into(),
                    || "still off screen".into(),
                ),
            ))
        }
        Verb::Focus => {
            if !before.node.focusable {
                return Err(unsupported(verb));
            }
            // SAFETY: live call.
            if let Some(c) = call(|| unsafe { e.SetFocus() })? {
                return Ok((Method::SetFocus, c));
            }
            let until = Instant::now() + READ_BACK;
            loop {
                // SAFETY: live calls; compares two live elements.
                let has = unsafe {
                    uia.automation
                        .GetFocusedElement()
                        .and_then(|f| uia.automation.CompareElements(&f, e))
                        .is_ok_and(|b| b.as_bool())
                };
                if has {
                    return Ok((Method::SetFocus, Check::Confirmed("has the focus".into())));
                }
                if Instant::now() >= until {
                    return Ok((
                        Method::SetFocus,
                        Check::NotConfirmed("the focus is elsewhere".into()),
                    ));
                }
                std::thread::sleep(POLL);
            }
        }
    }
}

fn gone_after() -> Check {
    Check::Unclear("the control disappeared after the action".into())
}

fn state_check(
    read: Option<(Fresh, bool)>,
    yes: impl FnOnce(&Fresh) -> String,
    no: impl FnOnce() -> String,
) -> Check {
    match read {
        Some((f, true)) => Check::Confirmed(yes(&f)),
        Some((_, false)) => Check::NotConfirmed(no()),
        None => gone_after(),
    }
}

/// See `Automation::bring_to_front`.
pub(crate) fn bring_to_front(uia: &Uia, window: crate::display::Handle) -> Result<(), ActError> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, SW_RESTORE, ShowWindow,
    };
    let h = window.hwnd();
    // SAFETY: plain calls on a window handle Windows validates.
    unsafe {
        if GetForegroundWindow() == h {
            return Ok(());
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let e = uia.automation.ElementFromHandle(h).map_err(classify)?;
        e.SetFocus().map_err(classify)?;
    }
    let until = Instant::now() + READ_BACK;
    // SAFETY: plain query.
    while unsafe { GetForegroundWindow() } != h {
        if Instant::now() >= until {
            // Say why when it is Windows' rule, not a failure.
            let front = crate::display::foreground_window();
            if let Some(f) = front
                && f.elevated == Some(true)
                && !crate::elevate::is_elevated()
            {
                return Err(Refusal::AdminInFront { window: f.title }.into());
            }
            return Err(Refusal::NotInFront.into());
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}
