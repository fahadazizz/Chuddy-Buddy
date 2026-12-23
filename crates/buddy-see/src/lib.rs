//! What Buddy sees: one observation of the screen that combines pixels,
//! UI Automation and OCR, with numbered controls a model can refer to.

pub mod marks;
pub mod select;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use buddy_core::Rect;
use buddy_win::{
    Automation, Capturer, Frame, Monitor, OcrLine, Reader, WindowInfo, foreground_window, monitors,
};
use serde::Serialize;

pub use select::{Element, Selection, select};

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Read text with OCR too (slower; needed where UI Automation is blind).
    pub ocr: bool,
    /// OCR upscale factor. 1 is best for a whole screen: on 9-12 pt UI text it
    /// read 97.5 % of characters in 0.12 s, where 2x read 95.0 % in 0.73 s and
    /// 3x 98.8 % in 1.8 s (tests/known_window.rs). Upscaling pays off only for
    /// a small region re-read.
    pub ocr_upscale: u32,
    /// Most controls to number.
    pub element_limit: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            ocr: true,
            ocr_upscale: 1,
            element_limit: 300,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Timings {
    pub capture_ms: f64,
    pub uia_ms: f64,
    pub ocr_ms: f64,
    pub total_ms: f64,
}

/// Everything Buddy knows about the screen at one moment.
#[derive(Debug, Serialize)]
pub struct Observation {
    pub monitor: Monitor,
    pub window: Option<WindowInfo>,
    #[serde(skip)]
    pub frame: Frame,
    pub elements: Vec<Element>,
    /// More controls were present than were numbered.
    pub elements_truncated: bool,
    /// OCR lines not already covered by a control's name.
    pub texts: Vec<OcrLine>,
    pub timings: Timings,
    /// Why parts of the picture may be missing, in plain words.
    pub warnings: Vec<String>,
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

/// True when the OCR line just repeats a control's own label.
fn covered(line: &OcrLine, elements: &[Element]) -> bool {
    let text = line.text.to_lowercase();
    let c = line.rect.center();
    elements.iter().any(|e| {
        e.rect.contains(c) && !e.name.is_empty() && {
            let name = e.name.to_lowercase();
            name.contains(&text) || text.contains(&name)
        }
    })
}

impl Eyes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks at the monitor holding the foreground window (or the primary one).
    pub async fn look(&self, options: Options) -> Result<Observation, SeeError> {
        let started = Instant::now();
        let mut warnings = Vec::new();
        let window = foreground_window();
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
            .filter(|w| w.visible && !w.minimized && !w.cloaked);
        if let Some(w) = &window
            && w.elevated == Some(true)
        {
            warnings.push(format!(
                "\"{}\" runs as administrator; Buddy can see it but can't read its controls or act in it",
                w.title
            ));
        }

        let capture = async {
            let t = Instant::now();
            let frame = self.capturer.monitor(&monitor).await;
            (frame, t.elapsed())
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
        let ((frame, capture_time), (tree, uia_time)) = tokio::join!(capture, uia);
        let frame = frame?;

        let visible = readable
            .and_then(|w| w.rect.intersect(monitor.rect))
            .unwrap_or(Rect::new(0, 0, 0, 0));
        let selection = match tree {
            Some(Ok(tree)) => {
                if tree.truncated {
                    warnings.push(format!(
                        "the window has over {} controls; only the first were read",
                        tree.nodes.len()
                    ));
                }
                select(&tree.nodes, visible, options.element_limit)
            }
            Some(Err(e)) => {
                warnings.push(e.to_string());
                Selection {
                    elements: Vec::new(),
                    truncated: false,
                }
            }
            None => Selection {
                elements: Vec::new(),
                truncated: false,
            },
        };
        if selection.truncated {
            warnings.push(format!(
                "only {} controls are numbered",
                selection.elements.len()
            ));
        }

        let mut texts = Vec::new();
        let mut ocr_time = Duration::ZERO;
        if options.ocr {
            let t = Instant::now();
            match self.reader.read(frame.clone(), options.ocr_upscale).await {
                Ok(lines) => {
                    texts = lines
                        .into_iter()
                        .filter(|l| !covered(l, &selection.elements))
                        .collect()
                }
                Err(e) => warnings.push(e.to_string()),
            }
            ocr_time = t.elapsed();
        }

        Ok(Observation {
            monitor,
            window,
            frame,
            elements: selection.elements,
            elements_truncated: selection.truncated,
            texts,
            timings: Timings {
                capture_ms: ms(capture_time),
                uia_ms: ms(uia_time),
                ocr_ms: ms(ocr_time),
                total_ms: ms(started.elapsed()),
            },
            warnings,
        })
    }
}

impl Observation {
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
                e.name,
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
            out.push('\n');
        }
        if !self.texts.is_empty() {
            let _ = writeln!(out, "Other text on screen (OCR):");
            for l in &self.texts {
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
