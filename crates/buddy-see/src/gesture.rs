//! Every pointer and touch gesture a person makes, as Buddy's hands take it:
//! where it lands (a control, a point inside a control or the window in
//! 0–1000 coordinates, or a point on another window for drags between
//! windows), what steps it runs, and where its effect should show.

use std::time::Duration;

use buddy_core::{Modifiers, Point};
use buddy_win::Handle;
use buddy_win::pointer::{self, Button, Step};
use buddy_win::touch::{self, Frame};

use crate::Observation;

/// Where a gesture lands.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Target {
    /// The middle of the control with this id in the look.
    Element(u32),
    /// A point inside a control: 0–1000 across its width and height.
    InElement { id: u32, x: u16, y: u16 },
    /// A point inside the look's window: 0–1000 across it.
    InWindow { x: u16, y: u16 },
    /// A screen point inside the look's window.
    Point(Point),
    /// A screen point on another window (the far end of a drag between
    /// windows). It must show that window when the gesture is planned.
    Other { window: Handle, at: Point },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TouchGesture {
    Tap(Target),
    LongPress {
        at: Target,
        ms: u32,
    },
    Swipe {
        from: Target,
        to: Target,
        ms: u32,
    },
    /// Two fingers on `at`, from `from_span` to `to_span` pixels apart.
    Pinch {
        at: Target,
        from_span: i32,
        to_span: i32,
        ms: u32,
    },
    Rotate {
        at: Target,
        radius: i32,
        degrees: f64,
        ms: u32,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Gesture {
    /// `count` clicks (1–3) with `keys` held (Ctrl-click, Shift-click...).
    Click {
        at: Target,
        button: Button,
        count: u32,
        keys: Modifiers,
    },
    /// Press and hold.
    Hold {
        at: Target,
        button: Button,
        ms: u32,
    },
    /// Rest the pointer on each point in turn (tooltips, cascading menus).
    /// The pointer stays while Buddy checks the effect.
    Hover {
        path: Vec<Target>,
        rest_ms: u32,
    },
    /// Press at `from`, move past Windows' drag threshold, glide to `to`,
    /// dwell there, release. `keys` held throughout (Ctrl copies...).
    Drag {
        from: Target,
        to: Target,
        button: Button,
        keys: Modifiers,
        dwell_ms: u32,
    },
    /// Turn the wheel at `at`: `down` notches toward the end of the content
    /// (negative: toward the start), `right` notches sideways.
    Wheel {
        at: Target,
        down: i32,
        right: i32,
        keys: Modifiers,
    },
    Touch(TouchGesture),
}

impl Gesture {
    pub fn click(at: Target) -> Self {
        Self::Click {
            at,
            button: Button::Left,
            count: 1,
            keys: Modifiers::default(),
        }
    }
}

/// What a gesture runs, and where its effect should show (a point and the
/// half-size of the box to compare there).
#[derive(Debug)]
pub(crate) struct Plan {
    pub run: Run,
    pub marks: Vec<(Point, i32)>,
    pub read_back: ReadBack,
}

/// How a gesture's own effect can be read back without an expectation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ReadBack {
    None,
    /// The control pressed on: its state (value, checked, selected, open)
    /// should change.
    Control(crate::Element),
    /// The wheel turned: the content should move the other way.
    Scroll {
        down: i32,
        right: i32,
    },
}

#[derive(Debug)]
pub(crate) enum Run {
    Mouse {
        steps: Vec<Step>,
        also: Vec<Handle>,
        /// Keep the pointer in place while the effect is checked (hover).
        keep: bool,
    },
    Touch {
        frames: Vec<Frame>,
    },
}

fn vks(keys: Modifiers) -> Vec<u16> {
    [
        (Modifiers::CTRL, 0x11),
        (Modifiers::SHIFT, 0x10),
        (Modifiers::ALT, 0x12),
        (Modifiers::WIN, 0x5B),
    ]
    .into_iter()
    .filter(|(m, _)| keys.contains(*m))
    .map(|(_, vk)| vk)
    .collect()
}

fn scale(start: i32, size: i32, v: u16) -> i32 {
    start + (size - 1).max(0) * i32::from(v.min(1000)) / 1000
}

impl Target {
    /// The screen point, and the other window it is on (if any). Err: why
    /// the target can't be used.
    pub(crate) fn resolve(&self, before: &Observation) -> Result<(Point, Option<Handle>), String> {
        self.resolve_in(before, false)
    }

    /// `anywhere`: the point may be outside the window (where a drag drops:
    /// moving a window by its title bar). The lease still refuses to drop
    /// into a window the gesture was not given.
    pub(crate) fn resolve_in(
        &self,
        before: &Observation,
        anywhere: bool,
    ) -> Result<(Point, Option<Handle>), String> {
        let window = before.window.as_ref().ok_or("no window is in front")?;
        let element = |id: u32| {
            before
                .elements
                .iter()
                .find(|e| e.id == id)
                .ok_or_else(|| format!("there is no control [{id}] in that look"))
        };
        let (at, other) = match *self {
            Self::Element(id) => (element(id)?.rect.center(), None),
            Self::InElement { id, x, y } => {
                let r = element(id)?.rect;
                (
                    Point {
                        x: scale(r.x, r.w, x),
                        y: scale(r.y, r.h, y),
                    },
                    None,
                )
            }
            Self::InWindow { x, y } => {
                let r = window.rect;
                (
                    Point {
                        x: scale(r.x, r.w, x),
                        y: scale(r.y, r.h, y),
                    },
                    None,
                )
            }
            Self::Point(p) => (p, None),
            Self::Other { window: w, at } => {
                if pointer::window_at(at) != w {
                    return Err(format!(
                        "({}, {}) does not show the other window (something covers it)",
                        at.x, at.y
                    ));
                }
                return Ok((at, Some(w)));
            }
        };
        // Inside the window, or on a popup it opened (a menu, a drop-down).
        if !anywhere && !window.rect.contains(at) && !pointer::shows(&[window.handle], at) {
            return Err(format!("({}, {}) is outside the window", at.x, at.y));
        }
        Ok((at, other))
    }

    /// The control this target presses on, if it names one.
    fn control(&self, before: &Observation) -> Option<crate::Element> {
        let id = match *self {
            Self::Element(id) | Self::InElement { id, .. } => id,
            _ => return None,
        };
        before.elements.iter().find(|e| e.id == id).cloned()
    }

    fn describe(&self, before: &Observation) -> String {
        let named = |id: u32| {
            before
                .elements
                .iter()
                .find(|e| e.id == id)
                .map(|e| format!("[{id}] {}", crate::hands::label(e)))
                .unwrap_or_else(|| format!("[{id}] (not in the look)"))
        };
        match *self {
            Self::Element(id) => named(id),
            Self::InElement { id, x, y } => format!("({x}, {y})/1000 of {}", named(id)),
            Self::InWindow { x, y } => format!("({x}, {y})/1000 of the window"),
            Self::Point(p) => format!("({}, {})", p.x, p.y),
            Self::Other { at, .. } => format!("({}, {}) on another window", at.x, at.y),
        }
    }
}

fn ms(v: u32) -> Duration {
    Duration::from_millis(u64::from(v))
}

impl Gesture {
    pub(crate) fn describe(&self, before: &Observation) -> String {
        let keys = |k: Modifiers| {
            if k.is_empty() {
                String::new()
            } else {
                let names: Vec<&str> = [
                    (Modifiers::CTRL, "Ctrl"),
                    (Modifiers::SHIFT, "Shift"),
                    (Modifiers::ALT, "Alt"),
                    (Modifiers::WIN, "Win"),
                ]
                .into_iter()
                .filter(|(m, _)| k.contains(*m))
                .map(|(_, n)| n)
                .collect();
                format!("{}+", names.join("+"))
            }
        };
        match self {
            Self::Click {
                at,
                button,
                count,
                keys: k,
            } => {
                let times = ["", "double ", "triple "]
                    .get((*count as usize).saturating_sub(1))
                    .unwrap_or(&"");
                format!(
                    "{}{times}click {button:?} at {}",
                    keys(*k),
                    at.describe(before)
                )
            }
            Self::Hold { at, button, ms } => {
                format!("hold {button:?} {ms} ms at {}", at.describe(before))
            }
            Self::Hover { path, rest_ms } => format!(
                "hover {rest_ms} ms along {}",
                path.iter()
                    .map(|t| t.describe(before))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
            Self::Drag {
                from,
                to,
                button,
                keys: k,
                ..
            } => format!(
                "{}drag {button:?} from {} to {}",
                keys(*k),
                from.describe(before),
                to.describe(before)
            ),
            Self::Wheel {
                at,
                down,
                right,
                keys: k,
            } => format!(
                "{}wheel {down} down, {right} right at {}",
                keys(*k),
                at.describe(before)
            ),
            Self::Touch(t) => match t {
                TouchGesture::Tap(at) => format!("tap {}", at.describe(before)),
                TouchGesture::LongPress { at, ms } => {
                    format!("long press {ms} ms on {}", at.describe(before))
                }
                TouchGesture::Swipe { from, to, .. } => format!(
                    "swipe from {} to {}",
                    from.describe(before),
                    to.describe(before)
                ),
                TouchGesture::Pinch {
                    at,
                    from_span,
                    to_span,
                    ..
                } => format!(
                    "pinch {from_span} -> {to_span} px at {}",
                    at.describe(before)
                ),
                TouchGesture::Rotate { at, degrees, .. } => {
                    format!("rotate {degrees} degrees at {}", at.describe(before))
                }
            },
        }
    }

    /// Resolves the targets and builds the steps. Err: why it can't be done.
    pub(crate) fn plan(&self, before: &Observation) -> Result<Plan, String> {
        let at = |t: &Target| t.resolve(before);
        let mouse = |steps, also, keep| Run::Mouse { steps, also, keep };
        Ok(match self {
            Self::Click {
                at: t,
                button,
                count,
                keys,
            } => {
                if !(1..=3).contains(count) {
                    return Err(format!("{count} clicks: Buddy clicks 1, 2 or 3 times"));
                }
                let (p, _) = at(t)?;
                Plan {
                    run: mouse(
                        pointer::click_steps(p, *button, *count, &vks(*keys)),
                        vec![],
                        false,
                    ),
                    marks: vec![(p, 24)],
                    read_back: t.control(before).map_or(ReadBack::None, ReadBack::Control),
                }
            }
            Self::Hold {
                at: t,
                button,
                ms: hold,
            } => {
                let (p, _) = at(t)?;
                Plan {
                    run: mouse(
                        vec![
                            Step::Move(p),
                            Step::Down(*button),
                            Step::Wait(ms(*hold)),
                            Step::Up(*button),
                        ],
                        vec![],
                        false,
                    ),
                    marks: vec![(p, 24)],
                    read_back: t.control(before).map_or(ReadBack::None, ReadBack::Control),
                }
            }
            Self::Hover { path, rest_ms } => {
                if path.is_empty() {
                    return Err("a hover needs at least one point".into());
                }
                let points: Vec<Point> = path
                    .iter()
                    .map(|t| at(t).map(|x| x.0))
                    .collect::<Result<_, _>>()?;
                let last = *points.last().unwrap();
                Plan {
                    run: mouse(pointer::hover_steps(&points, ms(*rest_ms)), vec![], true),
                    // A tooltip or menu shows near the pointer.
                    marks: vec![(last, 160)],
                    read_back: ReadBack::None,
                }
            }
            Self::Drag {
                from,
                to,
                button,
                keys,
                dwell_ms,
            } => {
                let (a, _) = at(from)?;
                let (b, other) = to.resolve_in(before, true)?;
                Plan {
                    run: mouse(
                        pointer::drag_steps(a, b, *button, &vks(*keys), ms(*dwell_ms)),
                        other.into_iter().collect(),
                        false,
                    ),
                    marks: vec![(a, 24), (b, 24)],
                    // A slider's thumb, a splitter: the control dragged changes.
                    read_back: from
                        .control(before)
                        .map_or(ReadBack::None, ReadBack::Control),
                }
            }
            Self::Wheel {
                at: t,
                down,
                right,
                keys,
            } => {
                let (p, _) = at(t)?;
                let k = vks(*keys);
                let mut steps = vec![Step::Move(p)];
                steps.extend(k.iter().map(|&v| Step::KeyDown(v)));
                // One notch at a time, as a wheel turns: apps scroll per notch.
                let n = down.abs().max(right.abs());
                for i in 0..n {
                    steps.push(Step::Wheel {
                        vertical: if i < down.abs() {
                            -120 * down.signum()
                        } else {
                            0
                        },
                        horizontal: if i < right.abs() {
                            120 * right.signum()
                        } else {
                            0
                        },
                    });
                    steps.push(Step::Wait(Duration::from_millis(30)));
                }
                steps.extend(k.iter().rev().map(|&v| Step::KeyUp(v)));
                Plan {
                    run: mouse(steps, vec![], false),
                    marks: vec![(p, 120)],
                    // With a modifier the wheel zooms or switches, not scrolls.
                    read_back: if keys.is_empty() {
                        ReadBack::Scroll {
                            down: *down,
                            right: *right,
                        }
                    } else {
                        ReadBack::None
                    },
                }
            }
            Self::Touch(t) => {
                let (frames, marks) = match t {
                    TouchGesture::Tap(x) => {
                        let (p, _) = at(x)?;
                        (touch::tap(p), vec![(p, 24)])
                    }
                    TouchGesture::LongPress { at: x, ms: hold } => {
                        let (p, _) = at(x)?;
                        (touch::long_press(p, ms(*hold)), vec![(p, 24)])
                    }
                    TouchGesture::Swipe { from, to, ms: over } => {
                        let (a, _) = at(from)?;
                        let (b, _) = at(to)?;
                        (touch::swipe(a, b, ms(*over)), vec![(a, 48), (b, 48)])
                    }
                    TouchGesture::Pinch {
                        at: x,
                        from_span,
                        to_span,
                        ms: over,
                    } => {
                        let (p, _) = at(x)?;
                        (
                            touch::pinch(p, *from_span, *to_span, ms(*over)),
                            vec![(p, 120)],
                        )
                    }
                    TouchGesture::Rotate {
                        at: x,
                        radius,
                        degrees,
                        ms: over,
                    } => {
                        let (p, _) = at(x)?;
                        (
                            touch::rotate(p, *radius, *degrees, ms(*over)),
                            vec![(p, 120)],
                        )
                    }
                };
                // Every finger must land inside the window.
                let window = before.window.as_ref().ok_or("no window is in front")?;
                for f in &frames {
                    for (_, p) in &f.contacts {
                        if !window.rect.contains(*p) {
                            return Err(format!(
                                "a finger at ({}, {}) would be outside the window",
                                p.x, p.y
                            ));
                        }
                    }
                }
                let read_back = match t {
                    TouchGesture::Tap(x) | TouchGesture::LongPress { at: x, .. } => {
                        x.control(before).map_or(ReadBack::None, ReadBack::Control)
                    }
                    _ => ReadBack::None,
                };
                Plan {
                    run: Run::Touch { frames },
                    marks,
                    read_back,
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::tests::{el, obs};
    use buddy_core::{Rect, Role};

    /// A look at an 800x600 window at (0, 0) with one button at (100, 100)
    /// sized 200x50.
    fn look() -> Observation {
        let mut button = el(1, Role::Button, "OK", None);
        button.rect = Rect::new(100, 100, 200, 50);
        obs(1, "Form", vec![button], &[])
    }

    #[test]
    fn targets_resolve_in_thousandths_and_stay_inside() {
        let o = look();
        let at = |t: Target| t.resolve(&o).map(|x| x.0);
        assert_eq!(at(Target::Element(1)), Ok(Point { x: 200, y: 125 }));
        assert_eq!(
            at(Target::InElement { id: 1, x: 0, y: 0 }),
            Ok(Point { x: 100, y: 100 })
        );
        assert_eq!(
            at(Target::InElement {
                id: 1,
                x: 1000,
                y: 1000
            }),
            Ok(Point { x: 299, y: 149 })
        );
        assert_eq!(
            at(Target::InWindow { x: 500, y: 500 }),
            Ok(Point { x: 399, y: 299 })
        );
        assert!(
            at(Target::Element(9))
                .unwrap_err()
                .contains("no control [9]")
        );
        assert!(
            at(Target::Point(Point { x: 900, y: 10 }))
                .unwrap_err()
                .contains("outside the window")
        );
    }

    #[test]
    fn plans_hold_keys_around_clicks_and_turn_the_wheel_the_right_way() {
        let o = look();
        let plan = Gesture::Click {
            at: Target::Element(1),
            button: Button::Left,
            count: 2,
            keys: Modifiers::CTRL,
        }
        .plan(&o)
        .unwrap();
        let Run::Mouse { steps, keep, .. } = plan.run else {
            panic!("a click is a mouse gesture")
        };
        assert!(!keep);
        assert_eq!(
            steps
                .iter()
                .filter(|s| **s == Step::Down(Button::Left))
                .count(),
            2
        );
        assert_eq!(steps[1], Step::KeyDown(0x11));
        assert_eq!(steps.last(), Some(&Step::KeyUp(0x11)));
        assert!(
            Gesture::Click {
                at: Target::Element(1),
                button: Button::Left,
                count: 4,
                keys: Modifiers::default()
            }
            .plan(&o)
            .is_err()
        );

        // Down the content is a wheel turn toward the person (negative).
        let wheel = Gesture::Wheel {
            at: Target::Element(1),
            down: 3,
            right: 0,
            keys: Modifiers::default(),
        }
        .plan(&o)
        .unwrap();
        let Run::Mouse { steps, .. } = wheel.run else {
            panic!()
        };
        let turns: Vec<i32> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Wheel { vertical, .. } => Some(*vertical),
                _ => None,
            })
            .collect();
        assert_eq!(turns, vec![-120, -120, -120]);
    }

    #[test]
    fn a_hover_keeps_the_pointer_and_touch_stays_inside_the_window() {
        let o = look();
        let hover = Gesture::Hover {
            path: vec![Target::Element(1)],
            rest_ms: 400,
        }
        .plan(&o)
        .unwrap();
        assert!(matches!(hover.run, Run::Mouse { keep: true, .. }));
        // A pinch wider than the window would put a finger outside it.
        let wide = Gesture::Touch(TouchGesture::Pinch {
            at: Target::Element(1),
            from_span: 100,
            to_span: 900,
            ms: 200,
        });
        assert!(wide.plan(&o).unwrap_err().contains("outside the window"));
        let ok = Gesture::Touch(TouchGesture::Pinch {
            at: Target::Element(1),
            from_span: 50,
            to_span: 300,
            ms: 200,
        });
        assert!(matches!(ok.plan(&o).unwrap().run, Run::Touch { .. }));
    }
}
