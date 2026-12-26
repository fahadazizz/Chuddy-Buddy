//! Rules every observation must satisfy, whatever the app. They say nothing
//! about an app's content, only that what Buddy reports is consistent and
//! usable, so they apply to apps nobody has written expectations for: run them
//! on any window (tests/real_apps.rs) and at run time to catch Buddy's own
//! mistakes.

use buddy_core::Rect;

use crate::{Observation, OcrScope};

/// Two boxes this close are one control marked twice.
const SAME_BOX: i32 = 2;
/// A look slower than this is a problem, not just slow (warm looks on real
/// apps took 70-200 ms; see tests/real_apps.rs).
pub const LOOK_BUDGET_MS: f64 = 1500.0;

fn clean(s: &str) -> bool {
    !s.chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || buddy_win::is_format_mark(c))
}

/// What is wrong with `obs`, in plain words; empty when nothing is.
pub fn problems(obs: &Observation) -> Vec<String> {
    let mut out = Vec::new();
    let monitor = obs.monitor.rect;
    let visible: Rect = obs
        .window
        .as_ref()
        .and_then(|w| w.rect.intersect(monitor))
        .unwrap_or(monitor);
    let inside = |r: Rect| visible.intersect(r) == Some(r);

    let mut focused = 0;
    for (i, e) in obs.elements.iter().enumerate() {
        let tag = format!("[{}] {} {:?}", e.id, e.role.as_str(), e.name);
        if e.id as usize != i + 1 {
            out.push(format!("{tag}: numbered {} but is number {}", e.id, i + 1));
        }
        if e.rect.is_empty() || !inside(e.rect) {
            out.push(format!(
                "{tag}: box {:?} is not inside the window {visible:?}",
                e.rect
            ));
        }
        if e.password && e.value.is_some() {
            out.push(format!("{tag}: a password field's value was read"));
        }
        let texts = std::iter::once(&e.name)
            .chain(e.value.as_ref())
            .chain(&e.details);
        if texts.into_iter().any(|t| !clean(t)) {
            out.push(format!("{tag}: text holds invisible control characters"));
        }
        focused += usize::from(e.focused);
    }
    if focused > 1 {
        out.push(format!("{focused} controls claim the keyboard focus"));
    }
    for (i, a) in obs.elements.iter().enumerate() {
        for b in &obs.elements[i + 1..] {
            if a.rect.near(b.rect, SAME_BOX) {
                out.push(format!(
                    "[{}] {:?} and [{}] {:?} mark the same box",
                    a.id, a.name, b.id, b.name
                ));
            }
        }
    }

    for t in &obs.app_texts {
        if !inside(t.rect) {
            out.push(format!("app text {:?} is outside the window", t.text));
        }
        if t.text.trim().is_empty() || !clean(&t.text) {
            out.push(format!(
                "app text {:?} is empty or holds control characters",
                t.text
            ));
        }
    }

    let ocr_area = match obs.ocr_scope {
        OcrScope::ActiveWindow => visible,
        OcrScope::Screen => monitor,
    };
    for l in &obs.ocr_texts {
        let c = l.rect.center();
        if !ocr_area.contains(c) {
            out.push(format!(
                "OCR line {:?} is outside what OCR was asked to read",
                l.text
            ));
        }
        if let Some(t) = obs.app_texts.iter().find(|t| t.rect.contains(c)) {
            out.push(format!(
                "OCR line {:?} repeats app text {:?}, which is exact",
                l.text, t.text
            ));
        }
    }

    if obs.timings.total_ms > LOOK_BUDGET_MS {
        out.push(format!(
            "the look took {:.0} ms (budget {LOOK_BUDGET_MS:.0})",
            obs.timings.total_ms
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Element, TextItem, Timings};
    use buddy_core::{Point, Role};
    use buddy_win::{Actions, Frame, Handle, Monitor, OcrLine, WindowInfo};
    use std::time::Instant;

    fn element(id: u32, name: &str, rect: Rect) -> Element {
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
            dialog: None,
            details: Vec::new(),
            text_node: None,
            named_by_layout: false,
            node: 0,
        }
    }

    fn observation() -> Observation {
        Observation {
            monitor: Monitor {
                handle: Handle(1),
                device: "DISPLAY1".into(),
                rect: Rect::new(0, 0, 1366, 768),
                work: Rect::new(0, 0, 1366, 720),
                dpi: 96,
                primary: true,
            },
            window: Some(WindowInfo {
                handle: Handle(2),
                title: "App".into(),
                class: "AppClass".into(),
                pid: 1,
                process: Some("app.exe".into()),
                rect: Rect::new(100, 100, 600, 400),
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
            elements: vec![
                element(1, "Save", Rect::new(120, 120, 80, 30)),
                element(2, "Cancel", Rect::new(220, 120, 80, 30)),
            ],
            elements_truncated: false,
            app_texts: vec![TextItem {
                text: "Total $12.50".into(),
                rect: Rect::new(120, 200, 200, 20),
            }],
            ocr_texts: vec![OcrLine {
                text: "SALE".into(),
                rect: Rect::new(400, 300, 60, 20),
                words: Vec::new(),
            }],
            ocr_scope: OcrScope::ActiveWindow,
            timings: Timings {
                total_ms: 150.0,
                ..Timings::default()
            },
            warnings: Vec::new(),
            not_responding: false,
            private: false,
            clipboard: 0,
            tree: None,
            remote: None,
        }
    }

    #[test]
    fn a_consistent_observation_has_no_problems() {
        assert_eq!(problems(&observation()), Vec::<String>::new());
    }

    #[test]
    fn every_broken_rule_is_reported() {
        let mut o = observation();
        o.elements[1].id = 5; // numbering
        o.elements
            .push(element(3, "Ghost", Rect::new(900, 600, 50, 20))); // outside
        o.elements
            .push(element(4, "Save again", Rect::new(121, 121, 80, 30))); // same box
        o.elements[0].focused = true;
        o.elements[1].focused = true; // two foci
        o.elements[0].password = true;
        o.elements[0].value = Some("hunter2".into()); // secret read
        o.elements[1].name = "Can\u{200e}cel".into(); // invisible mark
        o.ocr_texts.push(OcrLine {
            text: "Total S12.50".into(),
            rect: Rect::new(122, 202, 190, 16),
            words: Vec::new(),
        }); // repeats exact text
        o.ocr_texts.push(OcrLine {
            text: "elsewhere".into(),
            rect: Rect::new(1000, 50, 80, 20),
            words: Vec::new(),
        }); // outside the window
        o.timings.total_ms = 2400.0;
        let p = problems(&o).join("\n");
        for needle in [
            "numbered 5 but is number 2",
            "\"Ghost\": box",
            "mark the same box",
            "2 controls claim the keyboard focus",
            "password field's value was read",
            "invisible control characters",
            "repeats app text",
            "outside what OCR was asked to read",
            "the look took 2400 ms",
        ] {
            assert!(p.contains(needle), "missing {needle:?} in:\n{p}");
        }
    }
}
