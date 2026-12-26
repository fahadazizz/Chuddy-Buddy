//! What Buddy sees: one observation of the screen that combines pixels,
//! UI Automation and OCR, with numbered controls a model can refer to.

pub mod check;
pub mod gesture;
pub mod hands;
pub mod marks;
pub mod privacy;
pub mod remote;
pub mod select;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use buddy_core::Rect;
use buddy_win::{
    Automation, Capturer, Frame, Monitor, OcrLine, Prep, Reader, WindowInfo, foreground_window,
    monitors,
};
use serde::Serialize;

pub use select::{Element, Selection, TextItem, select, select_texts};

/// Which pixels OCR reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, serde::Deserialize)]
pub enum OcrScope {
    /// The active window's visible part; the whole screen when no window is
    /// active. Other windows' text stays out of what the model is told: on
    /// four real apps it was 14-68 % of the text, unrelated to the task and
    /// possibly private (tests/real_apps.rs).
    #[default]
    ActiveWindow,
    /// The whole monitor, other windows included. Only when the person asks
    /// about the screen as a whole.
    Screen,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Read text with OCR too (slower; needed where UI Automation is blind).
    pub ocr: bool,
    pub ocr_scope: OcrScope,
    /// How the screen is prepared for OCR; see [`Prep::SCREEN`].
    pub ocr_prep: Prep,
    /// Most controls to number.
    pub element_limit: usize,
    /// Most app text items to keep.
    pub text_limit: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            ocr: true,
            ocr_scope: OcrScope::ActiveWindow,
            ocr_prep: Prep::SCREEN,
            element_limit: 300,
            text_limit: 400,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct Timings {
    pub capture_ms: f64,
    pub uia_ms: f64,
    pub ocr_ms: f64,
    pub total_ms: f64,
}

/// Everything Buddy knows about the screen at one moment.
#[derive(Debug, Serialize, serde::Deserialize)]
pub struct Observation {
    pub monitor: Monitor,
    pub window: Option<WindowInfo>,
    #[serde(skip)]
    pub frame: Frame,
    pub elements: Vec<Element>,
    /// More controls were present than were numbered.
    pub elements_truncated: bool,
    /// Static text the app reports through UI Automation. Exact.
    pub app_texts: Vec<TextItem>,
    /// Text read from pixels where the app reports none (images, canvases,
    /// apps without accessibility). Approximate: Windows OCR gets about 1 in 5
    /// number or symbol tokens wrong on small UI text, and a second read can't
    /// tell which (tests/ocr_bench.rs).
    pub ocr_texts: Vec<OcrLine>,
    /// What `ocr_texts` covers.
    pub ocr_scope: OcrScope,
    pub timings: Timings,
    /// Why parts of the picture may be missing, in plain words.
    pub warnings: Vec<String>,
    /// The app in front did not answer UI Automation: its controls are
    /// missing from this look because it is busy or hung, not because they
    /// are gone.
    #[serde(default)]
    pub not_responding: bool,
    /// The window in front is private (privacy.rs): blacked out, unread,
    /// and Buddy does not act in it.
    #[serde(default)]
    pub private: bool,
    /// The clipboard's change count at the look: a cut or copy shows as a
    /// change, though nothing on screen may change (hands.rs).
    #[serde(default)]
    pub clipboard: u32,
    /// The UI Automation snapshot the elements came from: actions on them go
    /// through it (hands.rs). None when the controls couldn't be read.
    #[serde(skip)]
    pub tree: Option<u64>,
    /// When the look was taken by Buddy's elevated copy (remote.rs): its
    /// number there, which actions on it name. None for a look taken here.
    #[serde(default)]
    pub remote: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum SeeError {
    #[error("no monitor is active")]
    NoMonitor,
    #[error(transparent)]
    Capture(#[from] buddy_win::CaptureError),
}

/// Buddy's eyes. Each OS service runs on its own watched thread, so one
/// frozen app can't blind the rest.
#[derive(Debug, Default)]
pub struct Eyes {
    capturer: Capturer,
    automation: Automation,
    reader: Reader,
    /// Chromium windows already read once (see `CHROMIUM_WARMUP`).
    warmed: Mutex<HashSet<buddy_win::Handle>>,
    /// How fast each app showed the effect of recent actions (hands.rs).
    pace: Mutex<std::collections::HashMap<String, Vec<std::time::Duration>>>,
    /// The person's cursor, left where a hover rested so what it opened
    /// stays open for the next gesture (hands.rs).
    parked: hands::Parked,
    /// Windows never looked at or acted in (privacy.rs).
    privacy: privacy::Privacy,
}

/// Chromium (Chrome, Edge, Brave, Electron apps) builds its accessibility tree
/// only after a client first asks. Measured on a cold window: the first read
/// had the browser's own 63 controls but none of the page's; a read 140 ms
/// later had all of them (tests/chromium_cold.rs). So the first read of each
/// Chromium window is repeated after this pause.
const CHROMIUM_WARMUP: Duration = Duration::from_millis(250);

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

/// The OCR lines that add something: not inside text the app reports exactly,
/// and not just repeating a control's own label.
fn ocr_only(lines: Vec<OcrLine>, elements: &[Element], app_texts: &[TextItem]) -> Vec<OcrLine> {
    lines
        .into_iter()
        .filter(|line| {
            let c = line.rect.center();
            let text = line.text.to_lowercase();
            let in_app_text = app_texts.iter().any(|t| t.rect.contains(c));
            // OCR of a control's own name, value or details adds nothing.
            let repeats_a_control = elements.iter().any(|e| {
                e.rect.contains(c)
                    && std::iter::once(&e.name)
                        .chain(e.value.as_ref())
                        .chain(&e.details)
                        .any(|s| {
                            let s = s.trim().to_lowercase();
                            !s.is_empty() && (s.contains(&text) || text.contains(&s))
                        })
            });
            !in_app_text && !repeats_a_control
        })
        .collect()
}

/// Shortens long text for the model, on a character boundary.
fn short(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

impl Eyes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Eyes that also keep out of the windows the person listed (buddy.toml
    /// `[privacy] private`), besides the built-in password managers.
    pub fn with_privacy(listed: &[String]) -> Self {
        Self {
            privacy: privacy::Privacy::new(listed),
            ..Self::default()
        }
    }

    /// Brings `window` to the front the way Buddy does (UI Automation).
    pub async fn bring_to_front(&self, window: buddy_win::Handle) -> Result<(), String> {
        self.automation
            .bring_to_front(window)
            .await
            .map_err(|e| e.to_string())
    }

    /// Whether Buddy keeps out of this window.
    pub fn is_private(&self, w: &buddy_win::WindowInfo) -> bool {
        self.privacy.is_private(w)
    }

    /// Looks at the monitor holding the foreground window (or the primary one).
    pub async fn look(&self, options: Options) -> Result<Observation, SeeError> {
        let started = Instant::now();
        let mut warnings = Vec::new();
        let mut window = foreground_window();
        // A private window in front: never read, its title withheld.
        let private = window.as_ref().is_some_and(|w| self.privacy.is_private(w));
        if private {
            if let Some(w) = window.as_mut() {
                w.title = privacy::PRIVATE_TITLE.to_owned();
            }
            warnings.push(
                "the window in front is private (a password manager or one you listed): Buddy \
                 does not look at it or act in it"
                    .to_owned(),
            );
        }
        let all = monitors();
        let monitor = window
            .as_ref()
            .and_then(|w| all.iter().find(|m| m.handle == w.monitor))
            .or_else(|| all.first())
            .cloned()
            .ok_or(SeeError::NoMonitor)?;

        // A window we may read: visible, not minimized, not hidden by the shell.
        let readable = window
            .as_ref()
            .filter(|w| w.visible && !w.minimized && !w.cloaked && !private);
        if let Some(w) = &window
            && w.elevated == Some(true)
        {
            warnings.push(format!(
                "\"{}\" runs as administrator; Buddy can see it but can't read its controls or act in it",
                w.title
            ));
        }

        // The pixels OCR reads: the active window's visible part, unless the
        // whole screen was asked for or no window is active.
        let scope = match (options.ocr_scope, readable) {
            (OcrScope::ActiveWindow, None) => OcrScope::Screen,
            (scope, _) => scope,
        };
        let ocr_area = match scope {
            OcrScope::ActiveWindow => readable.and_then(|w| w.rect.intersect(monitor.rect)),
            OcrScope::Screen if private => None,
            OcrScope::Screen => Some(monitor.rect),
        };

        // OCR starts as soon as the frame exists and runs alongside UI Automation.
        let capture_and_read = async {
            let t = Instant::now();
            let mut frame = self.capturer.monitor(&monitor).await;
            // Private windows go black before anything reads the pixels.
            if let Ok(f) = frame.as_mut() {
                for w in buddy_win::visible_windows() {
                    if self.privacy.is_private(&w) {
                        f.blank(w.rect);
                    }
                }
            }
            let capture_time = t.elapsed();
            let pixels = match (&frame, options.ocr, ocr_area) {
                (Ok(f), true, Some(area)) => f.crop(area),
                _ => None,
            };
            let text = match pixels {
                Some(p) => {
                    let t = Instant::now();
                    Some((self.reader.read(p, options.ocr_prep).await, t.elapsed()))
                }
                None => None,
            };
            (frame, capture_time, text)
        };
        let uia = async {
            let t = Instant::now();
            let tree = match readable {
                Some(w) => {
                    let first_chromium_read = w.class.starts_with("Chrome_WidgetWin")
                        && self
                            .warmed
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(w.handle);
                    let mut tree = self.automation.snapshot(w.handle).await;
                    if first_chromium_read && tree.is_ok() {
                        tokio::time::sleep(CHROMIUM_WARMUP).await;
                        tree = self.automation.snapshot(w.handle).await;
                    }
                    Some(tree)
                }
                None => None,
            };
            (tree, t.elapsed())
        };
        let ((frame, capture_time, text), (tree, uia_time)) = tokio::join!(capture_and_read, uia);
        let frame = frame?;

        let visible = readable
            .and_then(|w| w.rect.intersect(monitor.rect))
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let empty = || Selection {
            elements: Vec::new(),
            truncated: false,
        };
        let tree_id = tree.as_ref().and_then(|t| t.as_ref().ok()).map(|t| t.id);
        let mut not_responding = false;
        let (selection, app_texts) = match tree {
            Some(Ok(tree)) => {
                if tree.truncated {
                    warnings.push(format!(
                        "the window has over {} controls; only the first were read",
                        tree.nodes.len()
                    ));
                }
                let selection = select(&tree.nodes, visible, options.element_limit);
                let (texts, cut) = select_texts(
                    &tree.nodes,
                    visible,
                    &selection.elements,
                    options.text_limit,
                );
                if cut {
                    warnings.push(format!(
                        "only the first {} pieces of app text are listed",
                        texts.len()
                    ));
                }
                (selection, texts)
            }
            Some(Err(e)) => {
                not_responding = matches!(e, buddy_win::UiaError::NotResponding);
                warnings.push(e.to_string());
                (empty(), Vec::new())
            }
            None => (empty(), Vec::new()),
        };
        if selection.truncated {
            warnings.push(format!(
                "only {} controls are numbered",
                selection.elements.len()
            ));
        }

        let (ocr_texts, ocr_time) = match text {
            Some((Ok(lines), t)) => (ocr_only(lines, &selection.elements, &app_texts), t),
            Some((Err(e), t)) => {
                warnings.push(e.to_string());
                (Vec::new(), t)
            }
            None => (Vec::new(), Duration::ZERO),
        };

        Ok(Observation {
            monitor,
            window,
            frame,
            elements: selection.elements,
            elements_truncated: selection.truncated,
            app_texts,
            ocr_texts,
            ocr_scope: scope,
            timings: Timings {
                capture_ms: ms(capture_time),
                uia_ms: ms(uia_time),
                ocr_ms: ms(ocr_time),
                total_ms: ms(started.elapsed()),
            },
            warnings,
            not_responding,
            private,
            clipboard: buddy_win::display::clipboard_seq(),
            tree: tree_id,
            remote: None,
        })
    }
}

impl Observation {
    /// This look without its pixels or controls snapshot: what crosses to
    /// another process (remote.rs).
    pub fn without_pixels(&self) -> Self {
        Self {
            monitor: self.monitor.clone(),
            window: self.window.clone(),
            frame: Frame::default(),
            elements: self.elements.clone(),
            elements_truncated: self.elements_truncated,
            app_texts: self.app_texts.clone(),
            ocr_texts: self.ocr_texts.clone(),
            ocr_scope: self.ocr_scope,
            timings: self.timings.clone(),
            warnings: self.warnings.clone(),
            not_responding: self.not_responding,
            private: self.private,
            clipboard: self.clipboard,
            tree: None,
            remote: self.remote,
        }
    }

    /// The observation as compact text for a language model.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        let m = &self.monitor;
        let _ = writeln!(
            out,
            "Screen {} {}x{} at ({}, {}), scale {}%",
            m.device,
            m.rect.w,
            m.rect.h,
            m.rect.x,
            m.rect.y,
            (m.scale() * 100.0).round()
        );
        match &self.window {
            Some(w) => {
                let _ = writeln!(
                    out,
                    "Active window: \"{}\" ({}) at ({}, {}) {}x{}",
                    w.title,
                    w.process.as_deref().unwrap_or("unknown app"),
                    w.rect.x,
                    w.rect.y,
                    w.rect.w,
                    w.rect.h
                );
            }
            None => out.push_str("No active window\n"),
        }
        let _ = writeln!(
            out,
            "Controls ({}{}):",
            self.elements.len(),
            if self.elements_truncated {
                ", more not shown"
            } else {
                ""
            }
        );
        for e in &self.elements {
            let c = e.rect.center();
            let _ = write!(
                out,
                "[{}] {} \"{}\" at ({}, {})",
                e.id,
                e.role.as_str(),
                short(&e.name, 120),
                c.x,
                c.y
            );
            if !e.enabled {
                out.push_str(" disabled");
            }
            if e.focused {
                out.push_str(" focused");
            }
            if e.password {
                out.push_str(" password");
            }
            if let Some(v) = &e.value {
                let _ = write!(out, " value=\"{v}\"");
            }
            if let Some(c) = e.checked {
                out.push_str(if c { " checked" } else { " unchecked" });
            }
            if e.selected == Some(true) {
                out.push_str(" selected");
            }
            if let Some(x) = e.expanded {
                out.push_str(if x { " open" } else { " closed" });
            }
            if !e.details.is_empty() {
                let _ = write!(out, " ({})", short(&e.details.join("; "), 240));
            }
            out.push('\n');
        }
        if !self.app_texts.is_empty() {
            let _ = writeln!(out, "Text in the window (exact, from the app):");
            for t in &self.app_texts {
                let c = t.rect.center();
                let _ = writeln!(out, "\"{}\" at ({}, {})", short(&t.text, 400), c.x, c.y);
            }
        }
        if !self.ocr_texts.is_empty() {
            let _ = writeln!(
                out,
                "Text read from the {} image (approximate: numbers and symbols are often \
                 misread; confirm before relying on an exact value):",
                match self.ocr_scope {
                    OcrScope::ActiveWindow => "window",
                    OcrScope::Screen => "screen",
                }
            );
            for l in &self.ocr_texts {
                let c = l.rect.center();
                let _ = writeln!(out, "\"{}\" at ({}, {})", l.text, c.x, c.y);
            }
        }
        for w in &self.warnings {
            let _ = writeln!(out, "Note: {w}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::Role;
    use buddy_win::{Actions, OcrWord};

    fn line(text: &str, rect: Rect) -> OcrLine {
        OcrLine {
            text: text.into(),
            rect,
            words: vec![OcrWord {
                text: text.into(),
                rect,
            }],
        }
    }

    #[test]
    fn ocr_is_kept_only_where_the_app_gives_no_text() {
        let app_texts = [TextItem {
            text: "Total $1,284.50".into(),
            rect: Rect::new(100, 100, 200, 20),
        }];
        let elements = [Element {
            id: 1,
            role: Role::Button,
            name: "Pay now".into(),
            rect: Rect::new(100, 200, 100, 30),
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
        }];
        let lines = vec![
            line("Total Sl,284.50", Rect::new(102, 102, 190, 16)), // misread copy of exact text
            line("Pay now", Rect::new(110, 205, 60, 18)),          // a control's own label
            line("Pay", Rect::new(110, 205, 30, 18)),              // part of that label
            line("SALE 50% OFF", Rect::new(400, 300, 150, 30)),    // text in an image
            line("$9", Rect::new(180, 205, 15, 18)), // inside a control, not its label
        ];
        let kept: Vec<_> = ocr_only(lines, &elements, &app_texts)
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(kept, ["SALE 50% OFF", "$9"]);
    }

    #[test]
    fn ocr_of_a_rows_value_or_details_is_dropped() {
        let row = Element {
            id: 1,
            role: Role::ListItem,
            name: "alpha report 2024".into(),
            rect: Rect::new(0, 100, 600, 24),
            enabled: true,
            focused: false,
            password: false,
            actions: Actions::default(),
            value: Some("alpha report 2024".into()),
            checked: None,
            selected: None,
            expanded: None,
            dialog: None,
            details: vec![
                "Date modified: 12/23/2026 9:07 AM".into(),
                "Size: 1 KB".into(),
            ],
            text_node: None,
            named_by_layout: false,
            node: 0,
        };
        let lines = vec![
            line("alpha report 2024", Rect::new(20, 103, 150, 18)),
            line("12/23/2026 9:07 AM", Rect::new(260, 103, 140, 18)),
            line("1 KB", Rect::new(520, 103, 30, 18)),
            line("Shared with Sam", Rect::new(20, 300, 140, 18)), // elsewhere
        ];
        let kept: Vec<_> = ocr_only(lines, &[row], &[])
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(kept, ["Shared with Sam"]);
    }

    #[test]
    fn long_text_is_shortened_on_a_character_boundary() {
        assert_eq!(short("21\u{b0}C today", 3), "21\u{b0}…");
        assert_eq!(short("short", 10), "short");
    }
}
