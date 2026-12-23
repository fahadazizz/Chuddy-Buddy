//! Turns a raw UI Automation tree into the numbered list of controls Buddy
//! (and the model) can act on. Pure logic, so it is fully unit-tested.

use buddy_core::{Rect, Role};
use buddy_win::{Actions, UiNode};
use serde::Serialize;

/// A control the model can refer to by `id`.
#[derive(Debug, Clone, PartialEq, Serialize)]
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

fn actionable(n: &UiNode) -> bool {
    if matches!(
        n.role,
        Role::ScrollBar | Role::Thumb | Role::Window | Role::Pane | Role::TitleBar
    ) {
        // Scrolling is its own action; windows and panes are containers.
        return n.actions.invoke || n.actions.toggle;
    }
    n.actions.any() || n.role.is_actionable() || (n.focusable && n.role == Role::Document)
}

/// End (exclusive) of each node's subtree in a pre-order list.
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

    drop_covered_containers(nodes, &mut kept);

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
#[derive(Debug, Clone, PartialEq, Serialize)]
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
    for n in nodes {
        if !matches!(n.role, Role::Text | Role::Header) || n.offscreen {
            continue;
        }
        let text = n.name.trim();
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
            checked: None,
            parent,
            depth,
        }
    }

    const SCREEN: Rect = Rect::new(0, 0, 1000, 800);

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
    fn subtree_ends_follow_depth() {
        let nodes = vec![
            node(Role::Window, "", SCREEN, None, 0),
            node(Role::Group, "", SCREEN, Some(0), 1),
            node(Role::Button, "", SCREEN, Some(1), 2),
            node(Role::Button, "", SCREEN, Some(0), 1),
        ];
        assert_eq!(subtree_ends(&nodes), [4, 3, 3, 4]);
    }
}
