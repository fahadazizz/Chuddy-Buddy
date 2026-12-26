//! Turns a raw UI Automation tree into the numbered list of controls Buddy
//! (and the model) can act on. Pure logic, so it is fully unit-tested.

use buddy_core::{Rect, Role};
use buddy_win::{Actions, UiNode};
use serde::Serialize;

/// A control the model can refer to by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Element {
    /// 1-based mark number, in reading order.
    pub id: u32,
    pub role: Role,
    /// What a person would call it: its own name, or the label inside it.
    pub name: String,
    /// The visible part, in physical virtual-desktop pixels.
    pub rect: Rect,
    pub enabled: bool,
    pub focused: bool,
    /// Never type secrets here without the person.
    pub password: bool,
    pub actions: Actions,
    pub value: Option<String>,
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// Read-only facts shown inside the control, such as a file row's
    /// "Date modified: 12/23/2026 9:07 AM".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
    /// The dialog this control sits in (UI Automation's IsDialog, any
    /// framework): its name and text, so a question it asks can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    /// Where text typed "into" this control goes, when that is a field inside
    /// it (a list row's editable Name cell); None: the control itself.
    #[serde(skip)]
    pub text_node: Option<usize>,
    /// The app gave this field no name; `name` is the label a person reads
    /// next to it on screen (left of it on its row, or just above it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named_by_layout: bool,
    /// Index of the source node in the UI tree.
    #[serde(skip)]
    pub node: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Selection {
    pub elements: Vec<Element>,
    /// More controls were visible than the limit allows.
    pub truncated: bool,
}

/// The smallest visible part worth marking; anything thinner can't be aimed at.
const MIN_SIDE: i32 = 4;
/// Two boxes this close are the same control drawn by nested wrappers.
const SAME_BOX_TOLERANCE: i32 = 2;

/// Controls whose value is the text they show. Others report something
/// else as their value: Chromium gives a page and each link its URL.
fn shows_its_value(role: Role) -> bool {
    matches!(
        role,
        Role::Edit | Role::Text | Role::ComboBox | Role::Spinner | Role::DataItem
    )
}

/// A field that shows a value which can be read but not changed (a file's
/// date in Explorer, a read-only box): information, not a place to type.
fn is_read_only_field(n: &UiNode) -> bool {
    n.read_only
        && shows_its_value(n.role)
        && !(n.actions.invoke || n.actions.toggle || n.actions.select || n.actions.expand)
}

fn actionable(n: &UiNode) -> bool {
    // A read-only field joins the control it sits in, or the window's text,
    // instead of being offered as a box to type into.
    if is_read_only_field(n) {
        return false;
    }
    if matches!(
        n.role,
        Role::ScrollBar | Role::Thumb | Role::Window | Role::Pane | Role::TitleBar
    ) {
        // Scrolling is its own action; windows and panes are containers.
        return n.actions.invoke || n.actions.toggle;
    }
    n.actions.any()
        || n.role.is_actionable()
        || (n.focusable && n.role == Role::Document)
        || is_surface(n)
}

/// A named surface the person points at and that takes the keyboard focus:
/// a canvas, a drawing area, a map, an image viewer. It has no UI Automation
/// action, but pointer gestures (draw, drag, pinch, wheel) act on it.
fn is_surface(n: &UiNode) -> bool {
    n.focusable && !n.name.trim().is_empty() && matches!(n.role, Role::Image | Role::Custom)
}

/// Two controls of one kind, with one name, on one box (a web page's two
/// logo links stacked on each other) are one thing to a person: one spot,
/// one name, and a click there reaches the one drawn on top. Keep that one,
/// the later in tree order, so the model gets one number for it.
fn drop_twins(kept: &mut Vec<Element>) {
    let mut i = 0;
    while i < kept.len() {
        let twin = kept[i + 1..].iter().any(|k| {
            k.role == kept[i].role
                && k.name == kept[i].name
                && !k.name.is_empty()
                && k.rect.near(kept[i].rect, SAME_BOX_TOLERANCE)
        });
        if twin {
            let gone = kept.remove(i);
            if let Some(k) = kept[i..]
                .iter_mut()
                .find(|k| k.rect.near(gone.rect, SAME_BOX_TOLERANCE) && k.name == gone.name)
            {
                k.focused |= gone.focused;
            }
        } else {
            i += 1;
        }
    }
}

/// The longest text taken as a field's label: longer is a sentence.
const LABEL_MAX_CHARS: usize = 60;

/// Names a field the app left unnamed after the label a person reads next to
/// it: WPF does not tie a text box to its Label, and plain text before a web
/// input is not its accessible name. Only when it is unambiguous; a wrong
/// name is worse than none:
/// - the label is short static text that is not part of another control (a
///   button's caption, a list row);
/// - it is the nearest such text left of the field on its row, or else just
///   above it and aligned with it, with no control between the two;
/// - no other field claims the same label.
fn name_from_labels(nodes: &[UiNode], ends: &[usize], kept: &mut [Element]) {
    let mut part_of_control = vec![false; nodes.len()];
    for k in kept.iter().filter(|k| !is_container(k.role)) {
        for p in &mut part_of_control[k.node..ends[k.node]] {
            *p = true;
        }
    }
    let labels: Vec<(Rect, String)> = nodes
        .iter()
        .enumerate()
        .filter(|(i, n)| n.role == Role::Text && !n.offscreen && !part_of_control[*i])
        .filter_map(|(_, n)| {
            let t = n.name.trim();
            (!t.is_empty() && t.chars().count() <= LABEL_MAX_CHARS && !t.contains('\n'))
                .then(|| (n.rect, t.to_owned()))
        })
        .collect();
    let mut claims: Vec<(usize, usize)> = Vec::new();
    for (fi, f) in kept.iter().enumerate() {
        if !f.name.is_empty() || !matches!(f.role, Role::Edit | Role::ComboBox | Role::Spinner) {
            continue;
        }
        let r = f.rect;
        let on_row = |l: Rect| (r.y..=r.bottom()).contains(&(l.y + l.h / 2));
        let left = labels
            .iter()
            .enumerate()
            .filter(|(_, (l, _))| {
                on_row(*l) && l.right() <= r.x + 2 && r.x - l.right() <= (r.h * 4).clamp(40, 200)
            })
            .max_by_key(|(_, (l, _))| l.right())
            .filter(|(_, (l, _))| {
                nothing_between(kept, fi, Rect::from_ltrb(l.right(), r.y, r.x, r.bottom()))
            });
        let above = || {
            labels
                .iter()
                .enumerate()
                .filter(|(_, (l, _))| {
                    l.bottom() <= r.y + 2
                        && r.y - l.bottom() <= r.h.max(24)
                        && l.x >= r.x - 8
                        && l.x <= r.x + r.w / 2
                })
                .max_by_key(|(_, (l, _))| l.bottom())
                .filter(|(_, (l, _))| {
                    nothing_between(kept, fi, Rect::from_ltrb(r.x, l.bottom(), r.right(), r.y))
                })
        };
        if let Some((li, _)) = left.or_else(above) {
            claims.push((fi, li));
        }
    }
    for &(fi, li) in &claims {
        if claims.iter().filter(|(_, l)| *l == li).count() == 1 {
            kept[fi].name = labels[li].1.clone();
            kept[fi].named_by_layout = true;
        }
    }
}

/// Whether no control but `me` overlaps `gap` (the space between a field and
/// its label) by more than a sliver.
fn nothing_between(kept: &[Element], me: usize, gap: Rect) -> bool {
    if gap.w <= 0 || gap.h <= 0 {
        return true;
    }
    kept.iter()
        .enumerate()
        .all(|(i, k)| i == me || k.rect.intersect(gap).is_none_or(|x| x.w < 3 || x.h < 3))
}

/// End (exclusive) of each node's subtree in a pre-order list.
/// The nearest dialog around node `i`, as its name and the texts inside it
/// (at most 400 characters); None outside any dialog.
fn dialog_text(nodes: &[UiNode], i: usize, ends: &[usize]) -> Option<String> {
    let mut at = Some(i);
    while let Some(k) = at {
        let n = &nodes[k];
        if n.dialog {
            let mut out = n.name.trim().to_owned();
            for t in &nodes[k + 1..ends[k].min(nodes.len())] {
                if t.role == Role::Text && !t.name.trim().is_empty() && !out.contains(t.name.trim())
                {
                    if !out.is_empty() {
                        out.push_str(" | ");
                    }
                    out.push_str(t.name.trim());
                }
                if out.len() > 400 {
                    break;
                }
            }
            return Some(out.chars().take(400).collect());
        }
        at = n.parent.map(|p| p as usize);
    }
    None
}

fn subtree_ends(nodes: &[UiNode]) -> Vec<usize> {
    let mut ends = vec![nodes.len(); nodes.len()];
    let mut open: Vec<usize> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        while let Some(&top) = open.last() {
            if nodes[top].depth >= n.depth {
                ends[top] = i;
                open.pop();
            } else {
                break;
            }
        }
        open.push(i);
    }
    ends
}

/// Controls a person names by the text drawn on them. Lists, grids, trees and
/// documents are never named after their first child. A group or custom
/// control is, because one that survives selection is a clickable card
/// (`drop_covered_containers` removes those with marked controls inside).
fn takes_inner_label(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::Custom
            | Role::DataItem
            | Role::Group
            | Role::HeaderItem
            | Role::Hyperlink
            | Role::ListItem
            | Role::MenuItem
            | Role::RadioButton
            | Role::SplitButton
            | Role::TabItem
            | Role::TreeItem
    )
}

/// A label for an unnamed control: the first named text inside it.
fn inner_label(nodes: &[UiNode], i: usize, end: usize) -> Option<String> {
    let inside = &nodes[i + 1..end];
    inside
        .iter()
        .find(|n| n.role.is_text() && !n.name.is_empty())
        .or_else(|| inside.iter().find(|n| !n.name.is_empty()))
        .map(|n| n.name.clone())
}

fn is_ancestor(nodes: &[UiNode], ancestor: usize, mut of: usize) -> bool {
    while let Some(p) = nodes[of].parent {
        let p = p as usize;
        if p == ancestor {
            return true;
        }
        of = p;
    }
    false
}

fn inside_named_text(nodes: &[UiNode], mut i: usize) -> bool {
    while let Some(p) = nodes[i].parent {
        i = p as usize;
        let n = &nodes[i];
        if matches!(n.role, Role::Text | Role::Header) && !n.name.trim().is_empty() {
            return true;
        }
    }
    false
}

/// A read-only value as a person reads it: "Type: Text Document", or just the
/// value when the label adds nothing.
fn read_only_text(n: &UiNode) -> Option<String> {
    if !is_read_only_field(n) || n.password || n.offscreen {
        return None;
    }
    let value = n.value.as_deref()?.trim();
    if value.is_empty() {
        return None;
    }
    let label = n.name.trim();
    Some(if label.is_empty() || label == value {
        value.to_owned()
    } else {
        format!("{label}: {value}")
    })
}

/// Most details kept for one control.
const MAX_DETAILS: usize = 8;

/// Fills each control's details from the read-only values inside it, except
/// one that only repeats the control's name (a file row's "Name" cell).
fn attach_details(nodes: &[UiNode], ends: &[usize], kept: &mut [Element]) {
    for e in kept.iter_mut() {
        for n in &nodes[e.node + 1..ends[e.node]] {
            if n.value.as_deref().map(str::trim) == Some(e.name.trim()) {
                continue;
            }
            if let Some(d) = read_only_text(n)
                && !e.details.contains(&d)
                && e.details.len() < MAX_DETAILS
            {
                e.details.push(d);
            }
        }
    }
}

fn is_row(role: Role) -> bool {
    matches!(role, Role::ListItem | Role::DataItem | Role::TreeItem)
}

/// Drops a field inside a row that only repeats the row's name, such as
/// Explorer's Name cell, which reports itself editable because a file can be
/// renamed in place: the row already stands for it, and two marks for one
/// file would only confuse.
///
/// The row remembers the cell as where its text goes (`text_node`): typing a
/// new name "into the row" reaches the field the app made editable.
fn drop_cells_repeating_their_row(nodes: &[UiNode], kept: &mut Vec<Element>) {
    // (cell, its row) for each cell that only repeats its row's name.
    let folds: Vec<(usize, usize)> = kept
        .iter()
        .enumerate()
        .filter_map(|(ci, cell)| {
            let value = cell
                .value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())?;
            let plain_field = !(cell.actions.invoke || cell.actions.toggle || cell.actions.expand);
            if !plain_field {
                return None;
            }
            let ri = kept.iter().position(|row| {
                is_row(row.role)
                    && row.node != cell.node
                    && row.name.trim() == value
                    && is_ancestor(nodes, row.node, cell.node)
            })?;
            Some((ci, ri))
        })
        .collect();
    for &(ci, ri) in &folds {
        let cell = &kept[ci];
        if cell.actions.value && !nodes[cell.node].read_only {
            let node = cell.node;
            kept[ri].text_node = Some(node);
        }
    }
    let mut i = 0;
    kept.retain(|_| {
        i += 1;
        !folds.iter().any(|&(ci, _)| ci == i - 1)
    });
}

/// Share of a container that kept controls inside it must cover before the
/// container itself is dropped (a table row whose cells are all marked).
const COVERED: f32 = 0.6;

/// Roles that mainly hold other controls. Web pages give such elements an
/// Invoke action whenever a click handler is attached.
fn is_container(role: Role) -> bool {
    matches!(
        role,
        Role::AppBar
            | Role::Custom
            | Role::DataGrid
            | Role::Document
            | Role::Group
            | Role::List
            | Role::Menu
            | Role::MenuBar
            | Role::Pane
            | Role::SemanticZoom
            | Role::StatusBar
            | Role::Tab
            | Role::Table
            | Role::ToolBar
            | Role::Tree
            | Role::Window
    )
}

/// Removes a control whose own mark would only confuse: a container with any
/// marked control inside it (a clickable panel around buttons), or any control
/// whose marked descendants cover most of it (a row behind its cells).
/// Coverage is sampled on a 16×16 grid, which is exact enough for a 60 %
/// threshold and cheap for hundreds of controls.
fn drop_covered_containers(nodes: &[UiNode], kept: &mut Vec<Element>) {
    const STEPS: i32 = 16;
    let covered: Vec<bool> = kept
        .iter()
        .map(|outer| {
            let inner: Vec<Rect> = kept
                .iter()
                .filter(|k| k.node != outer.node && is_ancestor(nodes, outer.node, k.node))
                .map(|k| k.rect)
                .collect();
            if inner.is_empty() {
                return false;
            }
            if is_container(outer.role) {
                return true;
            }
            let r = outer.rect;
            let mut hits = 0;
            for i in 0..STEPS {
                for j in 0..STEPS {
                    let p = buddy_core::Point {
                        x: r.x + (2 * i + 1) * r.w / (2 * STEPS),
                        y: r.y + (2 * j + 1) * r.h / (2 * STEPS),
                    };
                    if inner.iter().any(|q| q.contains(p)) {
                        hits += 1;
                    }
                }
            }
            hits as f32 / (STEPS * STEPS) as f32 >= COVERED
        })
        .collect();
    let mut flags = covered.into_iter();
    kept.retain(|_| !flags.next().unwrap_or(false));
}

/// Picks the controls inside `visible` (the window's part of the shared
/// monitor), numbers them in reading order, and keeps at most `limit`.
/// The focused control is always kept.
pub fn select(nodes: &[UiNode], visible: Rect, limit: usize) -> Selection {
    let ends = subtree_ends(nodes);
    let mut kept: Vec<Element> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if n.offscreen || !actionable(n) {
            continue;
        }
        let Some(rect) = n.rect.intersect(visible) else {
            continue;
        };
        if rect.w < MIN_SIDE || rect.h < MIN_SIDE {
            continue;
        }
        let name = if n.name.is_empty() && takes_inner_label(n.role) {
            inner_label(nodes, i, ends[i]).unwrap_or_default()
        } else {
            n.name.clone()
        };
        // An unnamed panel or document says nothing a model can use (an
        // Electron window's outer shell, a drag strip). Buttons stay unnamed:
        // their icon shows in the marked screenshot.
        if is_container(n.role) && name.is_empty() {
            continue;
        }
        let element = Element {
            id: 0,
            role: n.role,
            name,
            rect,
            enabled: n.enabled,
            focused: n.focused,
            password: n.password,
            actions: n.actions,
            value: n.value.clone(),
            checked: n.checked,
            selected: n.selected,
            expanded: n.expanded,
            details: Vec::new(),
            dialog: dialog_text(nodes, i, &ends),
            text_node: None,
            named_by_layout: false,
            node: i,
        };
        // A wrapper and the control it wraps share one box: keep the inner one,
        // which is what really acts, with the better of the two names.
        if let Some(pos) = kept
            .iter()
            .rposition(|k| k.rect.near(rect, SAME_BOX_TOLERANCE) && is_ancestor(nodes, k.node, i))
        {
            let outer = kept.remove(pos);
            let mut inner = element;
            if inner.name.is_empty() {
                inner.name = outer.name;
            }
            inner.focused |= outer.focused;
            kept.push(inner);
        } else {
            kept.push(element);
        }
    }

    drop_twins(&mut kept);
    drop_cells_repeating_their_row(nodes, &mut kept);
    drop_covered_containers(nodes, &mut kept);
    attach_details(nodes, &ends, &mut kept);
    name_from_labels(nodes, &ends, &mut kept);

    // Reading order: rows top to bottom (controls whose tops are within half a
    // typical row are one row), then left to right.
    kept.sort_by_key(|e| (e.rect.y / 12, e.rect.x, e.rect.y));
    let truncated = kept.len() > limit;
    if truncated {
        let focused = kept.iter().position(|e| e.focused);
        let mut chosen: Vec<Element> = kept.iter().take(limit).cloned().collect();
        if let Some(f) = focused.filter(|&f| f >= limit) {
            chosen.pop();
            chosen.push(kept[f].clone());
        }
        kept = chosen;
    }
    for (n, e) in kept.iter_mut().enumerate() {
        e.id = n as u32 + 1;
    }
    Selection {
        elements: kept,
        truncated,
    }
}

/// Text the app itself reports through UI Automation: exact, unlike text
/// read from pixels.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct TextItem {
    pub text: String,
    /// The visible part, in physical virtual-desktop pixels.
    pub rect: Rect,
}

/// The visible static text of a window (labels, headings, paragraphs, prices)
/// in reading order, at most `limit` items. Text that only repeats the name of
/// a marked control is left out: the control already carries it. Returns the
/// items and whether some were cut off by the limit.
pub fn select_texts(
    nodes: &[UiNode],
    visible: Rect,
    elements: &[Element],
    limit: usize,
) -> (Vec<TextItem>, bool) {
    let mut out: Vec<TextItem> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if n.offscreen {
            continue;
        }
        let owned;
        let text = if matches!(n.role, Role::Text | Role::Header) {
            // Text inside named text is a part of it (a WPF label holds a
            // text block with the same words, its access key marked "_"):
            // the outer text already says it.
            if inside_named_text(nodes, i) {
                continue;
            }
            n.name.trim()
        } else if let Some(t) = read_only_text(n) {
            // Read-only values inside a control are its details already.
            if elements
                .iter()
                .any(|e| e.node == i || is_ancestor(nodes, e.node, i))
            {
                continue;
            }
            owned = t;
            owned.as_str()
        } else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let Some(rect) = n.rect.intersect(visible) else {
            continue;
        };
        if rect.w < MIN_SIDE || rect.h < MIN_SIDE {
            continue;
        }
        let lower = text.to_lowercase();
        let labels_a_control = elements
            .iter()
            .any(|e| e.rect.contains(rect.center()) && e.name.to_lowercase().contains(&lower));
        let duplicate = out
            .iter()
            .any(|t| t.text == text && t.rect.near(rect, SAME_BOX_TOLERANCE));
        if !labels_a_control && !duplicate {
            out.push(TextItem {
                text: text.to_owned(),
                rect,
            });
        }
    }
    out.sort_by_key(|t| (t.rect.y / 12, t.rect.x, t.rect.y));
    let truncated = out.len() > limit;
    out.truncate(limit);
    (out, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: Role, name: &str, rect: Rect, parent: Option<u32>, depth: u16) -> UiNode {
        UiNode {
            role,
            name: name.into(),
            automation_id: String::new(),
            class: String::new(),
            framework: String::new(),
            rect,
            enabled: true,
            offscreen: false,
            password: false,
            focusable: false,
            focused: false,
            actions: Actions::default(),
            value: None,
            read_only: false,
            checked: None,
            selected: None,
            expanded: None,
            parent,
            depth,
            dialog: false,
        }
    }

    const SCREEN: Rect = Rect::new(0, 0, 1000, 800);

    fn read_only_cell(name: &str, value: &str, rect: Rect, parent: u32, depth: u16) -> UiNode {
        let mut n = node(Role::Edit, name, rect, Some(parent), depth);
        n.actions.value = true;
        n.read_only = true;
        n.value = Some(value.into());
        n
    }

    /// File Explorer's details view as UI Automation reports it: each file is a
    /// list item whose columns are read-only edit cells.
    fn explorer_rows() -> Vec<UiNode> {
        let mut nodes = vec![
            node(Role::Window, "Files", SCREEN, None, 0),
            node(
                Role::List,
                "Items View",
                Rect::new(0, 100, 900, 300),
                Some(0),
                1,
            ),
        ];
        for (k, (file, kind)) in [
            ("alpha report 2024", "Text Document"),
            ("beta-budget", "CSV File"),
        ]
        .iter()
        .enumerate()
        {
            let y = 110 + 28 * k as i32;
            let row = nodes.len() as u32;
            let mut item = node(Role::ListItem, file, Rect::new(10, y, 880, 24), Some(1), 2);
            item.actions.invoke = true;
            item.actions.select = true;
            item.actions.value = true;
            item.read_only = true;
            item.value = Some((*file).into());
            nodes.push(item);
            nodes.push(read_only_cell(
                "Name",
                file,
                Rect::new(30, y + 2, 240, 19),
                row,
                3,
            ));
            nodes.push(read_only_cell(
                "Date modified",
                "12/23/2026 9:07 AM",
                Rect::new(270, y + 2, 150, 19),
                row,
                3,
            ));
            nodes.push(read_only_cell(
                "Type",
                kind,
                Rect::new(420, y + 2, 120, 19),
                row,
                3,
            ));
            nodes.push(read_only_cell(
                "Size",
                "1 KB",
                Rect::new(540, y + 2, 80, 19),
                row,
                3,
            ));
        }
        nodes
    }

    #[test]
    fn a_row_is_the_control_and_its_read_only_cells_are_its_details() {
        let nodes = explorer_rows();
        let s = select(&nodes, SCREEN, 100);
        let got: Vec<_> = s
            .elements
            .iter()
            .map(|e| (e.role, e.name.as_str(), e.details.clone()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    Role::ListItem,
                    "alpha report 2024",
                    vec![
                        "Date modified: 12/23/2026 9:07 AM".to_owned(),
                        "Type: Text Document".to_owned(),
                        "Size: 1 KB".to_owned()
                    ]
                ),
                (
                    Role::ListItem,
                    "beta-budget",
                    vec![
                        "Date modified: 12/23/2026 9:07 AM".to_owned(),
                        "Type: CSV File".to_owned(),
                        "Size: 1 KB".to_owned()
                    ]
                ),
            ]
        );
        // The cells are details, so they are not repeated as window text.
        let (texts, _) = select_texts(&nodes, SCREEN, &s.elements, 100);
        assert!(texts.is_empty(), "{texts:?}");
    }

    #[test]
    fn an_editable_cell_repeating_its_row_folds_into_the_row() {
        let mut nodes = explorer_rows();
        // Explorer's Name cell reports itself editable (files can be renamed).
        nodes[3].read_only = false;
        let s = select(&nodes, SCREEN, 100);
        let names: Vec<_> = s
            .elements
            .iter()
            .map(|e| (e.role, e.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                (Role::ListItem, "alpha report 2024"),
                (Role::ListItem, "beta-budget")
            ]
        );
        // Text typed "into" the first row goes to its Name cell.
        assert_eq!(s.elements[0].text_node, Some(3));
        assert_eq!(s.elements[1].text_node, None, "its Name cell is read-only");
    }

    #[test]
    fn an_editable_cell_with_its_own_content_stays_a_control() {
        let mut nodes = explorer_rows();
        // A tags column you can type into.
        nodes[5].read_only = false;
        nodes[5].name = "Tags".into();
        nodes[5].value = Some("draft".into());
        let s = select(&nodes, SCREEN, 100);
        assert!(
            s.elements.iter().any(|e| e.role == Role::Edit
                && e.name == "Tags"
                && e.value.as_deref() == Some("draft")),
            "{:?}",
            s.elements
        );
    }

    #[test]
    fn a_page_or_link_url_value_is_not_window_text() {
        // Chromium reports a page's and a link's URL as their read-only value.
        let mut doc = node(Role::Document, "Shop", Rect::new(0, 0, 1000, 800), None, 0);
        doc.actions.value = true;
        doc.read_only = true;
        doc.value = Some("https://shop.example/cart".into());
        let mut link = node(
            Role::Hyperlink,
            "Open report",
            Rect::new(100, 100, 90, 20),
            Some(0),
            1,
        );
        link.actions.invoke = true;
        link.actions.value = true;
        link.read_only = true;
        link.value = Some("https://shop.example/report".into());
        let nodes = vec![doc, link];
        let s = select(&nodes, SCREEN, 100);
        assert!(s.elements.iter().any(|e| e.name == "Open report"));
        let (texts, _) = select_texts(&nodes, SCREEN, &s.elements, 100);
        assert!(texts.is_empty(), "{texts:?}");
    }

    #[test]
    fn text_inside_named_text_is_said_once() {
        let nodes = vec![
            node(Role::Window, "Form", SCREEN, None, 0),
            node(
                Role::Text,
                "Customer name:",
                Rect::new(100, 100, 120, 24),
                Some(0),
                1,
            ),
            node(
                Role::Text,
                "Customer _name:",
                Rect::new(105, 104, 110, 16),
                Some(1),
                2,
            ),
            // An unnamed text container does not hide its parts.
            node(Role::Text, "", Rect::new(100, 200, 200, 40), Some(0), 1),
            node(
                Role::Text,
                "Line one",
                Rect::new(100, 200, 200, 20),
                Some(3),
                2,
            ),
        ];
        let (texts, _) = select_texts(&nodes, SCREEN, &[], 100);
        let texts: Vec<_> = texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["Customer name:", "Line one"]);
    }

    #[test]
    fn a_read_only_field_on_its_own_is_window_text_not_a_control() {
        let nodes = vec![
            node(Role::Window, "Properties", SCREEN, None, 0),
            read_only_cell(
                "Location",
                "C:\\Users\\Sam\\Documents",
                Rect::new(100, 100, 300, 20),
                0,
                1,
            ),
            read_only_cell(
                "",
                "Read-only status text",
                Rect::new(100, 140, 300, 20),
                0,
                1,
            ),
        ];
        let s = select(&nodes, SCREEN, 100);
        assert!(s.elements.is_empty(), "{:?}", s.elements);
        let (texts, _) = select_texts(&nodes, SCREEN, &s.elements, 100);
        let texts: Vec<_> = texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Location: C:\\Users\\Sam\\Documents",
                "Read-only status text"
            ]
        );
    }

    #[test]
    fn a_named_focusable_surface_is_offered_but_a_picture_is_not() {
        let mut canvas = node(
            Role::Image,
            "Drawing canvas",
            Rect::new(0, 0, 9, 9),
            None,
            1,
        );
        canvas.focusable = true;
        let picture = node(Role::Image, "Logo", Rect::new(0, 0, 9, 9), None, 1);
        let mut unnamed = node(Role::Custom, "", Rect::new(0, 0, 9, 9), None, 1);
        unnamed.focusable = true;
        assert!(actionable(&canvas));
        assert!(!actionable(&picture));
        assert!(!actionable(&unnamed));
    }

    #[test]
    fn keeps_actionable_controls_in_reading_order() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(Role::Button, "OK", Rect::new(500, 400, 80, 30), Some(0), 1),
            node(Role::Text, "Hello", Rect::new(10, 10, 100, 20), Some(0), 1),
            node(
                Role::Button,
                "Cancel",
                Rect::new(400, 402, 80, 30),
                Some(0),
                1,
            ),
            node(
                Role::Hyperlink,
                "Help",
                Rect::new(10, 50, 40, 15),
                Some(0),
                1,
            ),
        ];
        let s = select(&nodes, SCREEN, 100);
        let names: Vec<_> = s.elements.iter().map(|e| (e.id, e.name.as_str())).collect();
        assert_eq!(names, [(1, "Help"), (2, "Cancel"), (3, "OK")]);
        assert!(!s.truncated);
    }

    #[test]
    fn drops_offscreen_tiny_and_outside_controls_and_clips_the_rest() {
        let mut hidden = node(
            Role::Button,
            "Hidden",
            Rect::new(10, 10, 50, 20),
            Some(0),
            1,
        );
        hidden.offscreen = true;
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            hidden,
            node(
                Role::Button,
                "Sliver",
                Rect::new(10, 100, 50, 2),
                Some(0),
                1,
            ),
            node(
                Role::Button,
                "Elsewhere",
                Rect::new(1200, 10, 50, 20),
                Some(0),
                1,
            ),
            node(
                Role::Button,
                "Edge",
                Rect::new(980, 300, 50, 20),
                Some(0),
                1,
            ),
        ];
        let s = select(&nodes, SCREEN, 100);
        assert_eq!(s.elements.len(), 1);
        assert_eq!(s.elements[0].name, "Edge");
        assert_eq!(
            s.elements[0].rect,
            Rect::new(980, 300, 20, 20),
            "clipped to the visible area"
        );
    }

    #[test]
    fn unnamed_controls_take_the_label_inside_them() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(Role::Button, "", Rect::new(10, 10, 100, 30), Some(0), 1),
            node(Role::Image, "", Rect::new(12, 12, 16, 16), Some(1), 2),
            node(Role::Text, "Save", Rect::new(30, 15, 40, 20), Some(1), 2),
            node(
                Role::Text,
                "Outside",
                Rect::new(200, 15, 40, 20),
                Some(0),
                1,
            ),
        ];
        let s = select(&nodes, SCREEN, 100);
        assert_eq!(s.elements[0].name, "Save");
    }

    #[test]
    fn nested_wrappers_with_the_same_box_become_one_control() {
        let mut item = node(
            Role::ListItem,
            "Inbox",
            Rect::new(10, 10, 200, 30),
            Some(0),
            1,
        );
        item.actions.select = true;
        let mut inner = node(Role::Button, "", Rect::new(11, 10, 199, 30), Some(1), 2);
        inner.actions.invoke = true;
        inner.focused = false;
        item.focused = true;
        let nodes = vec![node(Role::Window, "App", SCREEN, None, 0), item, inner];
        let s = select(&nodes, SCREEN, 100);
        assert_eq!(s.elements.len(), 1);
        let e = &s.elements[0];
        assert_eq!(
            (e.role, e.name.as_str(), e.focused),
            (Role::Button, "Inbox", true)
        );
        assert!(e.actions.invoke);
    }

    #[test]
    fn same_box_siblings_are_both_kept() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(Role::Button, "A", Rect::new(10, 10, 50, 20), Some(0), 1),
            node(Role::Button, "B", Rect::new(10, 10, 50, 20), Some(0), 1),
        ];
        assert_eq!(select(&nodes, SCREEN, 100).elements.len(), 2);
    }

    #[test]
    fn the_limit_keeps_the_focused_control() {
        let mut nodes = vec![node(Role::Window, "App", SCREEN, None, 0)];
        for i in 0..10 {
            nodes.push(node(
                Role::Button,
                &format!("b{i}"),
                Rect::new(10, 10 + i * 40, 50, 20),
                Some(0),
                1,
            ));
        }
        nodes[10].focused = true; // b9, last in reading order
        let s = select(&nodes, SCREEN, 3);
        assert!(s.truncated);
        let names: Vec<_> = s.elements.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b0", "b1", "b9"]);
        assert_eq!(
            s.elements.iter().map(|e| e.id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn containers_and_scrollbars_are_not_marked() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(Role::Pane, "Content", Rect::new(0, 0, 900, 800), Some(0), 1),
            node(
                Role::ScrollBar,
                "Vertical",
                Rect::new(900, 0, 20, 800),
                Some(0),
                1,
            ),
            node(Role::Group, "Toolbar", Rect::new(0, 0, 900, 40), Some(0), 1),
        ];
        assert!(select(&nodes, SCREEN, 100).elements.is_empty());
    }

    #[test]
    fn rows_and_grids_behind_their_cells_are_dropped() {
        let mut nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(Role::DataGrid, "", Rect::new(0, 100, 300, 60), Some(0), 1),
        ];
        nodes[1].actions.invoke = true;
        for row in 0..2 {
            let r = nodes.len() as u32;
            let mut item = node(
                Role::DataItem,
                "row",
                Rect::new(0, 100 + row * 30, 300, 30),
                Some(1),
                2,
            );
            item.actions.invoke = true;
            nodes.push(item);
            for col in 0..3 {
                let cell = Rect::new(col * 100, 100 + row * 30, 100, 30);
                nodes.push(node(
                    Role::DataItem,
                    &format!("r{row}c{col}"),
                    cell,
                    Some(r),
                    3,
                ));
            }
        }
        let s = select(&nodes, SCREEN, 100);
        let names: Vec<_> = s.elements.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["r0c0", "r0c1", "r0c2", "r1c0", "r1c1", "r1c2"]);
    }

    #[test]
    fn a_list_item_with_a_small_button_inside_keeps_both() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(
                Role::ListItem,
                "Report.pdf",
                Rect::new(0, 0, 400, 40),
                Some(0),
                1,
            ),
            node(
                Role::Button,
                "Delete",
                Rect::new(360, 5, 30, 30),
                Some(1),
                2,
            ),
        ];
        let names: Vec<_> = select(&nodes, SCREEN, 100)
            .elements
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["Report.pdf", "Delete"]);
    }

    #[test]
    fn a_clickable_panel_is_dropped_only_when_it_holds_marked_controls() {
        let mut panel = node(Role::Group, "", Rect::new(0, 0, 600, 400), Some(0), 1);
        panel.actions.invoke = true;
        let mut card = node(Role::Group, "", Rect::new(0, 500, 200, 80), Some(0), 1);
        card.actions.invoke = true;
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            panel,
            node(
                Role::Button,
                "Send",
                Rect::new(500, 350, 60, 30),
                Some(1),
                2,
            ),
            card,
            node(
                Role::Text,
                "Settings",
                Rect::new(20, 520, 80, 20),
                Some(3),
                2,
            ),
        ];
        let names: Vec<_> = select(&nodes, SCREEN, 100)
            .elements
            .into_iter()
            .map(|e| (e.role, e.name))
            .collect();
        assert_eq!(
            names,
            [
                (Role::Button, "Send".to_owned()),
                (Role::Group, "Settings".to_owned())
            ]
        );
    }

    #[test]
    fn a_document_with_nothing_marked_inside_is_kept() {
        let mut doc = node(
            Role::Document,
            "Text editor",
            Rect::new(0, 40, 1000, 700),
            Some(0),
            1,
        );
        doc.focusable = true;
        doc.actions.value = true;
        let nodes = vec![node(Role::Window, "Notepad", SCREEN, None, 0), doc];
        assert_eq!(select(&nodes, SCREEN, 100).elements[0].role, Role::Document);
    }

    #[test]
    fn containers_never_borrow_a_childs_label() {
        let mut grid = node(Role::DataGrid, "", Rect::new(0, 0, 400, 300), Some(0), 1);
        grid.actions.invoke = true;
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            grid,
            node(
                Role::Text,
                "Column Task",
                Rect::new(0, 0, 100, 20),
                Some(1),
                2,
            ),
        ];
        // Unnamed, so it is not marked at all, and never as "Column Task".
        assert!(select(&nodes, SCREEN, 100).elements.is_empty());
    }

    #[test]
    fn unnamed_shells_and_strips_are_not_marked() {
        let mut shell = node(Role::Document, "", SCREEN, Some(0), 1);
        shell.focusable = true;
        let mut strip = node(Role::Group, "", Rect::new(0, 0, 300, 10), Some(0), 1);
        strip.actions.invoke = true;
        let nodes = vec![node(Role::Window, "App", SCREEN, None, 0), shell, strip];
        assert!(select(&nodes, SCREEN, 100).elements.is_empty());
    }

    fn button(id: u32, name: &str, rect: Rect) -> Element {
        Element {
            id,
            role: Role::Button,
            name: name.into(),
            rect,
            enabled: true,
            focused: false,
            password: false,
            actions: Actions::default(),
            value: None,
            checked: None,
            selected: None,
            expanded: None,
            details: Vec::new(),
            dialog: None,
            text_node: None,
            named_by_layout: false,
            node: 0,
        }
    }

    #[test]
    fn app_text_is_kept_exactly_in_reading_order() {
        let mut hidden = node(
            Role::Text,
            "Scrolled away",
            Rect::new(10, 10, 100, 20),
            Some(0),
            1,
        );
        hidden.offscreen = true;
        let nodes = vec![
            node(Role::Window, "Shop", SCREEN, None, 0),
            node(
                Role::Text,
                "Total $1,284.50",
                Rect::new(400, 200, 120, 20),
                Some(0),
                1,
            ),
            node(
                Role::Header,
                "Your order",
                Rect::new(10, 100, 200, 30),
                Some(0),
                1,
            ),
            node(Role::Text, "   ", Rect::new(10, 300, 100, 20), Some(0), 1),
            node(
                Role::Text,
                "Elsewhere",
                Rect::new(1200, 300, 100, 20),
                Some(0),
                1,
            ),
            node(
                Role::Text,
                "21\u{b0}C",
                Rect::new(10, 200, 40, 20),
                Some(0),
                1,
            ),
            hidden,
        ];
        let (texts, truncated) = select_texts(&nodes, SCREEN, &[], 100);
        let got: Vec<_> = texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(got, ["Your order", "21\u{b0}C", "Total $1,284.50"]);
        assert!(!truncated);
    }

    #[test]
    fn a_label_that_names_its_control_is_left_to_the_control() {
        let nodes = vec![
            node(Role::Window, "App", SCREEN, None, 0),
            node(
                Role::Button,
                "Save changes",
                Rect::new(10, 10, 120, 30),
                Some(0),
                1,
            ),
            node(
                Role::Text,
                "Save changes",
                Rect::new(20, 15, 90, 20),
                Some(1),
                2,
            ),
            node(
                Role::Text,
                "Unsaved: 3 files",
                Rect::new(200, 15, 120, 20),
                Some(0),
                1,
            ),
        ];
        let elements = [button(1, "Save changes", Rect::new(10, 10, 120, 30))];
        let (texts, _) = select_texts(&nodes, SCREEN, &elements, 100);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "Unsaved: 3 files");
    }

    #[test]
    fn repeated_text_nodes_are_listed_once_and_the_limit_is_reported() {
        let mut nodes = vec![node(Role::Window, "App", SCREEN, None, 0)];
        for _ in 0..2 {
            nodes.push(node(
                Role::Text,
                "Inbox",
                Rect::new(10, 10, 60, 20),
                Some(0),
                1,
            ));
        }
        for i in 0..5 {
            nodes.push(node(
                Role::Text,
                &format!("row {i}"),
                Rect::new(10, 50 + i * 30, 60, 20),
                Some(0),
                1,
            ));
        }
        let (texts, truncated) = select_texts(&nodes, SCREEN, &[], 3);
        let got: Vec<_> = texts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(got, ["Inbox", "row 0", "row 1"]);
        assert!(truncated);
    }

    #[test]
    fn a_control_knows_the_dialog_around_it() {
        let mut d = node(Role::Pane, "Close account", SCREEN, Some(0), 1);
        d.dialog = true;
        let nodes = vec![
            node(Role::Window, "Page", SCREEN, None, 0),
            d,
            node(Role::Text, "Are you sure?", SCREEN, Some(1), 2),
            node(Role::Button, "Yes, I'm sure", SCREEN, Some(1), 2),
            node(Role::Button, "Outside", SCREEN, Some(0), 1),
        ];
        let ends = subtree_ends(&nodes);
        assert_eq!(
            dialog_text(&nodes, 3, &ends).as_deref(),
            Some("Close account | Are you sure?")
        );
        assert_eq!(dialog_text(&nodes, 4, &ends), None);
    }

    #[test]
    fn subtree_ends_follow_depth() {
        let nodes = vec![
            node(Role::Window, "", SCREEN, None, 0),
            node(Role::Group, "", SCREEN, Some(0), 1),
            node(Role::Button, "", SCREEN, Some(1), 2),
            node(Role::Button, "", SCREEN, Some(0), 1),
        ];
        assert_eq!(subtree_ends(&nodes), [4, 3, 3, 4]);
    }

    /// A form as WPF reports it: labels are text beside unnamed fields.
    fn form(extra: Vec<UiNode>) -> Vec<UiNode> {
        let field = |r: Rect| {
            let mut n = node(Role::Edit, "", r, Some(0), 1);
            n.actions.value = true;
            n.focusable = true;
            n
        };
        let mut nodes = vec![
            node(Role::Window, "Form", SCREEN, None, 0),
            node(
                Role::Text,
                "Customer name:",
                Rect::new(20, 50, 120, 24),
                Some(0),
                1,
            ),
            field(Rect::new(140, 50, 220, 24)),
            node(Role::Text, "City", Rect::new(20, 100, 60, 18), Some(0), 1),
            field(Rect::new(20, 120, 220, 24)),
            // Far from any label: must stay unnamed.
            field(Rect::new(600, 400, 220, 24)),
        ];
        nodes.extend(extra);
        nodes
    }

    fn names(sel: &Selection) -> Vec<(String, bool)> {
        sel.elements
            .iter()
            .filter(|e| e.role == Role::Edit)
            .map(|e| (e.name.clone(), e.named_by_layout))
            .collect()
    }

    #[test]
    fn an_unnamed_field_takes_the_label_beside_or_above_it_and_says_so() {
        let sel = select(&form(vec![]), SCREEN, 50);
        assert_eq!(
            names(&sel),
            [
                ("Customer name:".to_owned(), true),
                ("City".to_owned(), true),
                (String::new(), false),
            ]
        );
    }

    #[test]
    fn no_label_is_taken_across_a_control_or_shared_or_from_a_caption() {
        let mut button = node(Role::Button, "", Rect::new(500, 400, 80, 24), Some(0), 1);
        button.actions.invoke = true;
        let caption = node(Role::Text, "Go", Rect::new(510, 403, 60, 18), Some(6), 2);
        // A button between a label and the far field; its caption is no label.
        let blocked = form(vec![
            node(
                Role::Text,
                "Far label",
                Rect::new(420, 400, 70, 24),
                Some(0),
                1,
            ),
            button,
            caption,
        ]);
        let sel = select(&blocked, SCREEN, 50);
        assert_eq!(names(&sel)[2], (String::new(), false), "{:?}", names(&sel));

        // One label, a field right of it and another just under it: it could
        // be either's, so it names neither.
        let mut shared = form(vec![]);
        let mut under = shared[2].clone();
        under.rect = Rect::new(20, 76, 220, 22);
        shared.insert(3, under);
        let sel = select(&shared, SCREEN, 50);
        let n = names(&sel);
        assert_eq!(n[0], (String::new(), false), "{n:?}");
        assert_eq!(n[1], (String::new(), false), "{n:?}");
        assert_eq!(n[2], ("City".to_owned(), true), "{n:?}");

        // A sentence is not a label, and a named field keeps its own name.
        let mut prose = form(vec![]);
        prose[1].name =
            "Please enter the full name of the customer as it appears on the invoice".into();
        prose[4].name = "Town".into();
        let sel = select(&prose, SCREEN, 50);
        let n = names(&sel);
        assert_eq!(n[0], (String::new(), false));
        assert_eq!(n[1], ("Town".to_owned(), false));
    }

    #[test]
    fn twin_controls_on_one_box_are_marked_once_and_different_ones_stay() {
        let link = |name: &str, r: Rect| {
            let mut n = node(Role::Hyperlink, name, r, Some(0), 1);
            n.actions.invoke = true;
            n.focusable = true;
            n
        };
        let logo = Rect::new(73, 101, 77, 24);
        let nodes = vec![
            node(Role::Window, "Page", SCREEN, None, 0),
            link("Brave logo", logo),
            link("Brave logo", logo),
            // Same box, other name; same name, other box: both stay.
            link("Home", logo),
            link("Brave logo", Rect::new(300, 101, 77, 24)),
        ];
        let sel = select(&nodes, SCREEN, 50);
        let got: Vec<_> = sel
            .elements
            .iter()
            .map(|e| (e.name.as_str(), e.rect.x, e.node))
            .collect();
        assert_eq!(
            got,
            [
                ("Brave logo", 73, 2),
                ("Home", 73, 3),
                ("Brave logo", 300, 4)
            ]
        );
    }
}
