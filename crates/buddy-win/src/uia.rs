//! UI Automation: the controls of a window, read in one cached round trip.
//!
//! `BuildUpdatedCache` with a subtree scope fetches every property for the whole
//! control view at once, instead of thousands of cross-process calls. Transaction
//! timeouts make a frozen app fail fast; the worker watchdog covers the rest.

use std::time::{Duration, Instant};

use buddy_core::{Rect, Role};
use serde::Serialize;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::core::Interface;

use crate::com::Mta;
use crate::display::Handle;
use crate::worker::{Worker, WorkerError};

/// Actions a control supports through UI Automation patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, serde::Deserialize)]
pub struct Actions {
    pub invoke: bool,
    pub toggle: bool,
    pub select: bool,
    pub expand: bool,
    pub value: bool,
    pub scroll: bool,
}

impl Actions {
    pub const fn any(self) -> bool {
        self.invoke || self.toggle || self.select || self.expand || self.value
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UiNode {
    pub role: Role,
    pub name: String,
    pub automation_id: String,
    pub class: String,
    pub framework: String,
    /// Physical pixels on the virtual desktop.
    pub rect: Rect,
    pub enabled: bool,
    pub offscreen: bool,
    pub password: bool,
    pub focusable: bool,
    pub focused: bool,
    pub actions: Actions,
    /// Current text of a control with a value. Never read for password fields.
    pub value: Option<String>,
    /// The value can be read but not changed: a file's date in Explorer's
    /// list, a read-only field. Information, not something to type into.
    pub read_only: bool,
    /// Checked state of a toggle (None if indeterminate or not a toggle).
    pub checked: Option<bool>,
    /// Whether a selectable item (list row, tab, menu entry) is selected.
    pub selected: Option<bool>,
    /// Whether a drop-down, tree branch or menu is open.
    pub expanded: Option<bool>,
    pub parent: Option<u32>,
    pub depth: u16,
    /// UI Automation calls it a dialog (IsDialog): standard ones, WinUI
    /// content dialogs, web pages' dialog and alertdialog roles.
    #[serde(default)]
    pub dialog: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiTree {
    /// Names this snapshot for actions on its nodes (see `Automation::act`).
    pub id: u64,
    /// Pre-order: a parent always comes before its children.
    pub nodes: Vec<UiNode>,
    /// The walk stopped at the node limit.
    pub truncated: bool,
    #[serde(skip)]
    pub elapsed: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum UiaError {
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("the app is not responding, so its controls can't be read")]
    NotResponding,
    #[error("the window closed while it was being read")]
    Gone,
    /// UI Automation said the window is gone while Windows still has it
    /// (seen rarely, right after a hung app wakes): its controls can't be
    /// read at the moment, and nothing closed.
    #[error("the app's controls can't be read right now (the window is still open)")]
    Unavailable,
    #[error("UI Automation can't read this window: {0}")]
    Os(windows::core::Error),
}

impl From<windows::core::Error> for UiaError {
    fn from(e: windows::core::Error) -> Self {
        // UIA_E_TIMEOUT and UIA_E_ELEMENTNOTAVAILABLE (UIAutomationCoreApi.h).
        match e.code().0 as u32 {
            0x8013_1505 => Self::NotResponding,
            0x8004_0201 => Self::Gone,
            _ => Self::Os(e),
        }
    }
}

/// Longest text value kept per control; enough to see what's typed in a field.
pub(crate) const MAX_VALUE_CHARS: usize = 200;
/// Static text nodes carry whole paragraphs in their name, so names are kept
/// long; whoever shows them to a model shortens them there.
pub(crate) const MAX_NAME_CHARS: usize = 1000;

pub(crate) struct Uia {
    pub(crate) automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// One element's state, fresh, in one round trip (see act.rs).
    pub(crate) state_cache: IUIAutomationCacheRequest,
    /// The live elements of the last few snapshots, for actions on them.
    pub(crate) held: std::collections::VecDeque<Held>,
    next_id: u64,
    /// Last: leaves the apartment after the UIA objects are released.
    _com: Mta,
}

/// A snapshot's live elements, kept so an action can reach the very element
/// a look reported, and check it is still what the look saw.
pub(crate) struct Held {
    pub(crate) id: u64,
    pub(crate) elements: Vec<IUIAutomationElement>,
    pub(crate) seen: Vec<(Role, String)>,
}

/// Snapshots whose elements stay actionable: the current look and the one
/// before it, with room for a look taken while an action is verified.
const HELD_SNAPSHOTS: usize = 3;

pub(crate) const PROPERTIES: [UIA_PROPERTY_ID; 18] = [
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_AutomationIdPropertyId,
    UIA_ClassNamePropertyId,
    UIA_FrameworkIdPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsScrollPatternAvailablePropertyId,
    UIA_IsDialogPropertyId,
];

fn init() -> Result<Uia, String> {
    let made = (|| -> windows::core::Result<Uia> {
        let com = Mta::enter()?;
        // SAFETY: standard in-process COM activation of the UIA client.
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
        if let Ok(a2) = automation.cast::<IUIAutomation2>() {
            // SAFETY: plain setters on a live object. Milliseconds.
            unsafe {
                let _ = a2.SetConnectionTimeout(1500);
                let _ = a2.SetTransactionTimeout(2500);
            }
        }
        // SAFETY: builds a cache request on a live UIA object.
        let cache = unsafe {
            let cache = automation.CreateCacheRequest()?;
            for p in PROPERTIES {
                cache.AddProperty(p)?;
            }
            cache.AddProperty(UIA_ValueValuePropertyId)?;
            cache.AddProperty(UIA_ValueIsReadOnlyPropertyId)?;
            cache.AddProperty(UIA_ToggleToggleStatePropertyId)?;
            cache.AddProperty(UIA_SelectionItemIsSelectedPropertyId)?;
            cache.AddProperty(UIA_ExpandCollapseExpandCollapseStatePropertyId)?;
            cache.SetTreeScope(TreeScope_Subtree)?;
            cache.SetTreeFilter(&automation.ControlViewCondition()?)?;
            // Live elements: the real focus can be matched to them, a drop-down
            // asked for its selection, and (M2) controls acted on. Measured no
            // slower than cached-only elements (WPF form 222 -> 215 ms, WinForms
            // 94 -> 79 ms), with which identity checks failed on some elements.
            cache.SetAutomationElementMode(AutomationElementMode_Full)?;
            cache
        };
        let state_cache = crate::act::state_cache(&automation)?;
        Ok(Uia {
            automation,
            cache,
            state_cache,
            held: std::collections::VecDeque::new(),
            next_id: 1,
            _com: com,
        })
    })();
    made.map_err(|e| format!("UI Automation is unavailable: {e}"))
}

pub(crate) fn role(id: UIA_CONTROLTYPE_ID) -> Role {
    match id.0 {
        50000 => Role::Button,
        50001 => Role::Calendar,
        50002 => Role::CheckBox,
        50003 => Role::ComboBox,
        50004 => Role::Edit,
        50005 => Role::Hyperlink,
        50006 => Role::Image,
        50007 => Role::ListItem,
        50008 => Role::List,
        50009 => Role::Menu,
        50010 => Role::MenuBar,
        50011 => Role::MenuItem,
        50012 => Role::ProgressBar,
        50013 => Role::RadioButton,
        50014 => Role::ScrollBar,
        50015 => Role::Slider,
        50016 => Role::Spinner,
        50017 => Role::StatusBar,
        50018 => Role::Tab,
        50019 => Role::TabItem,
        50020 => Role::Text,
        50021 => Role::ToolBar,
        50022 => Role::ToolTip,
        50023 => Role::Tree,
        50024 => Role::TreeItem,
        50025 => Role::Custom,
        50026 => Role::Group,
        50027 => Role::Thumb,
        50028 => Role::DataGrid,
        50029 => Role::DataItem,
        50030 => Role::Document,
        50031 => Role::SplitButton,
        50032 => Role::Window,
        50033 => Role::Pane,
        50034 => Role::Header,
        50035 => Role::HeaderItem,
        50036 => Role::Table,
        50037 => Role::TitleBar,
        50038 => Role::Separator,
        50039 => Role::SemanticZoom,
        50040 => Role::AppBar,
        _ => Role::Unknown,
    }
}

pub(crate) fn text(b: &windows::core::BSTR) -> String {
    String::from_utf16_lossy(b)
}

/// Invisible formatting characters some apps wrap text in (Explorer puts
/// left-to-right marks around every date). They mean nothing to a reader and
/// break exact matching, so they are removed; all visible text is kept as is.
pub fn is_format_mark(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

pub(crate) fn visible_text(s: String) -> String {
    if s.chars().any(is_format_mark) {
        s.chars().filter(|&c| !is_format_mark(c)).collect()
    } else {
        s
    }
}

/// A .NET type name such as `System.Data.DataRowView`: what XAML and WinForms
/// apps show as the name of a bound item that was given none. It names the
/// program's data type, not anything on screen, so it counts as no name.
/// PascalCase segments only, at least three, so web addresses, file names and
/// version numbers never match.
pub(crate) fn is_type_name(s: &str) -> bool {
    let base = s.split(['`', '[']).next().unwrap_or(s);
    let parts: Vec<&str> = base.split('.').collect();
    parts.len() >= 3
        && parts.iter().all(|p| {
            let mut c = p.chars();
            c.next().is_some_and(|f| f.is_ascii_uppercase())
                && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

pub(crate) fn clip(s: String, max: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// Reads the cached properties of one element. Missing properties take
/// harmless defaults; a control is never dropped for one unreadable value.
pub(crate) fn node(e: &IUIAutomationElement, parent: Option<u32>, depth: u16) -> UiNode {
    let flag = |p: UIA_PROPERTY_ID| -> bool {
        // SAFETY: reads a property that is in the cache request.
        unsafe { e.GetCachedPropertyValue(p) }
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false)
    };
    // SAFETY: cached getters only read data fetched by BuildUpdatedCache.
    unsafe {
        let password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true);
        let actions = Actions {
            invoke: flag(UIA_IsInvokePatternAvailablePropertyId),
            toggle: flag(UIA_IsTogglePatternAvailablePropertyId),
            select: flag(UIA_IsSelectionItemPatternAvailablePropertyId),
            expand: flag(UIA_IsExpandCollapsePatternAvailablePropertyId),
            value: flag(UIA_IsValuePatternAvailablePropertyId),
            scroll: flag(UIA_IsScrollPatternAvailablePropertyId),
        };
        let value = (actions.value && !password)
            .then(|| e.GetCachedPropertyValue(UIA_ValueValuePropertyId).ok())
            .flatten()
            .and_then(|v: VARIANT| windows::core::BSTR::try_from(&v).ok())
            .map(|b| clip(visible_text(text(&b)), MAX_VALUE_CHARS));
        let read_only = actions.value && flag(UIA_ValueIsReadOnlyPropertyId);
        let checked = actions
            .toggle
            .then(|| {
                e.GetCachedPropertyValue(UIA_ToggleToggleStatePropertyId)
                    .ok()
            })
            .flatten()
            .and_then(|v| i32::try_from(&v).ok())
            .and_then(|s| match s {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            });
        let selected = actions
            .select
            .then(|| flag(UIA_SelectionItemIsSelectedPropertyId));
        let expanded = actions
            .expand
            .then(|| {
                e.GetCachedPropertyValue(UIA_ExpandCollapseExpandCollapseStatePropertyId)
                    .ok()
            })
            .flatten()
            .and_then(|v| i32::try_from(&v).ok())
            .and_then(|s| match s {
                0 => Some(false),    // collapsed
                1 | 2 => Some(true), // expanded, partly expanded
                _ => None,           // a leaf: nothing to open
            });
        let r = e.CachedBoundingRectangle().unwrap_or_default();
        UiNode {
            role: e.CachedControlType().map(role).unwrap_or(Role::Unknown),
            name: e
                .CachedName()
                .map(|b| visible_text(text(&b)))
                .ok()
                .filter(|n| !is_type_name(n))
                .map(|n| clip(n, MAX_NAME_CHARS))
                .unwrap_or_default(),
            automation_id: e.CachedAutomationId().map(|b| text(&b)).unwrap_or_default(),
            class: e.CachedClassName().map(|b| text(&b)).unwrap_or_default(),
            framework: e.CachedFrameworkId().map(|b| text(&b)).unwrap_or_default(),
            rect: Rect::from_ltrb(r.left, r.top, r.right, r.bottom),
            enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
            offscreen: e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(true),
            password,
            focusable: e
                .CachedIsKeyboardFocusable()
                .map(|b| b.as_bool())
                .unwrap_or(false),
            focused: e
                .CachedHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false),
            actions,
            value,
            read_only,
            checked,
            selected,
            expanded,
            parent,
            depth,
            dialog: flag(UIA_IsDialogPropertyId),
        }
    }
}

fn window_exists(window: Handle) -> bool {
    // SAFETY: plain query; Windows validates the handle.
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(window.hwnd())) }.as_bool()
}

fn snapshot(uia: &mut Uia, window: Handle, limit: usize) -> Result<UiTree, UiaError> {
    let started = Instant::now();
    // SAFETY: Windows validates the handle; the cache request is ours.
    let root = unsafe {
        uia.automation
            .ElementFromHandle(window.hwnd())?
            .BuildUpdatedCache(&uia.cache)?
    };
    let mut nodes = Vec::new();
    let mut truncated = false;
    // Elements to ask one more question after the walk (see below).
    let mut claims_focus = Vec::new();
    let mut drop_downs = Vec::new();
    let mut elements = Vec::new();
    // Iterative pre-order walk over the cached tree; no calls into the app.
    let mut stack: Vec<(IUIAutomationElement, Option<u32>, u16)> = vec![(root, None, 0)];
    while let Some((e, parent, depth)) = stack.pop() {
        if nodes.len() >= limit {
            truncated = true;
            break;
        }
        let index = nodes.len() as u32;
        let n = node(&e, parent, depth);
        if n.focused {
            claims_focus.push((index as usize, e.clone()));
        }
        if n.role == Role::ComboBox && n.value.is_none() && !n.password {
            drop_downs.push((index as usize, e.clone()));
        }
        nodes.push(n);
        elements.push(e.clone());
        // SAFETY: reads cached children; an element without children may return
        // an error or an empty array, both meaning "none".
        if let Ok(children) = unsafe { e.GetCachedChildren() } {
            // SAFETY: reads the length of a live, cached element array.
            let n = unsafe { children.Length() }.unwrap_or(0);
            for i in (0..n).rev() {
                // SAFETY: `i` is below the array's length.
                if let Ok(child) = unsafe { children.GetElement(i) } {
                    stack.push((child, Some(index), depth.saturating_add(1)));
                }
            }
        }
    }
    resolve_focus(uia, &mut nodes, &claims_focus);
    for (i, e) in &drop_downs {
        nodes[*i].value = selected_item(e);
    }
    let id = uia.next_id;
    uia.next_id += 1;
    if uia.held.len() >= HELD_SNAPSHOTS {
        uia.held.pop_front();
    }
    uia.held.push_back(Held {
        id,
        elements,
        seen: nodes.iter().map(|n| (n.role, n.name.clone())).collect(),
    });
    Ok(UiTree {
        id,
        nodes,
        truncated,
        elapsed: started.elapsed(),
    })
}

/// Windows has exactly one keyboard focus, but each element reports its own
/// flag and some get it wrong: a WinForms grid's current cell says it has the
/// focus even when the window is in the background. The focus Windows itself
/// reports decides; if it can't be read, no element is marked focused (no
/// claim is better than a wrong one: typing goes where the focus is).
fn resolve_focus(uia: &Uia, nodes: &mut [UiNode], claims: &[(usize, IUIAutomationElement)]) {
    if claims.is_empty() {
        return;
    }
    // SAFETY: plain query on a live UIA object.
    let focused = unsafe { uia.automation.GetFocusedElement() }.ok();
    for (i, e) in claims {
        nodes[*i].focused = focused.as_ref().is_some_and(|f| {
            // SAFETY: compares two live elements.
            unsafe { uia.automation.CompareElements(f, e) }.is_ok_and(|b| b.as_bool())
        });
    }
}

/// The chosen item of a drop-down that has no value: a non-editable combo box
/// reports its choice through the Selection pattern, not the Value pattern.
fn selected_item(e: &IUIAutomationElement) -> Option<String> {
    // SAFETY: live calls on a live element; failures just mean "unknown".
    unsafe {
        let pattern: IUIAutomationSelectionPattern =
            e.GetCurrentPatternAs(UIA_SelectionPatternId).ok()?;
        let chosen = pattern.GetCurrentSelection().ok()?;
        if chosen.Length().ok()? < 1 {
            return None;
        }
        let name = chosen.GetElement(0).ok()?.CurrentName().ok()?;
        let name = clip(visible_text(text(&name)), MAX_VALUE_CHARS);
        (!name.is_empty()).then_some(name)
    }
}

/// Reads windows through UI Automation on its own thread.
#[derive(Debug)]
pub struct Automation {
    worker: Worker<Uia>,
}

impl Default for Automation {
    fn default() -> Self {
        Self::new()
    }
}

impl Automation {
    /// Enough for complex apps; browsers with huge pages are cut off and flagged.
    pub const NODE_LIMIT: usize = 4000;

    pub fn new() -> Self {
        Self {
            worker: Worker::new("uia", init),
        }
    }

    /// Does `verb` to node `node` of snapshot `tree`, after checking the
    /// element is still what that snapshot saw. See act.rs.
    pub async fn act(
        &self,
        tree: u64,
        node: u32,
        verb: crate::act::Verb,
    ) -> Result<crate::act::Done, crate::act::ActError> {
        self.worker
            .run(crate::act::ACT_TIMEOUT, move |uia| {
                crate::act::act(uia, tree, node, &verb)
            })
            .await?
    }

    /// Brings `window` to the front and checks that it is. UI Automation's
    /// SetFocus on the window: from a background process it put the window
    /// in front 20 of 20 times on Calculator, Character Map and Explorer,
    /// where plain SetForegroundWindow managed 7 (Windows' foreground lock).
    pub async fn bring_to_front(&self, window: Handle) -> Result<(), crate::act::ActError> {
        self.worker
            .run(crate::act::ACT_TIMEOUT, move |uia| {
                crate::act::bring_to_front(uia, window)
            })
            .await?
    }

    /// All controls in `window`'s control view, at most `NODE_LIMIT`.
    pub async fn snapshot(&self, window: Handle) -> Result<UiTree, UiaError> {
        let read = || {
            self.worker.run(Duration::from_secs(4), move |uia| {
                snapshot(uia, window, Self::NODE_LIMIT)
            })
        };
        match read().await? {
            // "Gone" must mean closed. When the window is still there, UI
            // Automation's answer is wrong for the moment: reading changes
            // nothing in the app, so read once more, then say what is true.
            Err(UiaError::Gone) if window_exists(window) => {
                tracing::warn!(
                    ?window,
                    "UI Automation said gone, but the window is open; reading again"
                );
                tokio::time::sleep(Duration::from_millis(250)).await;
                match read().await? {
                    Err(UiaError::Gone) if window_exists(window) => Err(UiaError::Unavailable),
                    other => other,
                }
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dotnet_type_names_count_as_no_name() {
        for t in [
            "System.Data.DataRowView",
            "Windows.UI.Xaml.Controls.ListViewItem",
            "MyApp.ViewModels.OrderLine",
            "System.Collections.Generic.List`1[System.String]",
        ] {
            assert!(is_type_name(t), "{t}");
        }
        for t in [
            "www.example.com",
            "report.final.docx",
            "Version 1.2.3",
            "v1.2.3",
            "Mr. J. Smith",
            "README.md",
            "Total: 1,284.50",
            "A.B",
            "",
        ] {
            assert!(!is_type_name(t), "{t}");
        }
    }

    #[test]
    fn invisible_format_marks_are_removed_and_visible_text_kept() {
        let explorer_date = "\u{200e}12/\u{200e}23/\u{200e}2026 \u{200f}\u{200e}9:07 AM".to_owned();
        assert_eq!(visible_text(explorer_date), "12/23/2026 9:07 AM");
        let plain = "Total: $1,284.50 \u{2014} caf\u{e9} \u{202f}9:07".to_owned();
        assert_eq!(visible_text(plain.clone()), plain);
    }
}
