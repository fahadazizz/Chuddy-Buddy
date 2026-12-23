//! Touch gestures (tap, long press, swipe, pinch, rotate) through Windows'
//! synthetic pointer input: apps receive real touch input, no touch screen
//! needed. Same rules as the mouse lease (pointer.rs): the window must be in
//! front, a contact goes down only where the spot shows an allowed window,
//! the person's own input stops the gesture at once, every contact is lifted
//! on any exit, and the cursor is put back unless the person moved it.

use crate::halt::Mark;
use std::time::Duration;

use buddy_core::Point;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE,
    POINTER_FLAG_PRIMARY, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO,
    POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, PT_TOUCH, SetCursorPos, TOUCH_FLAG_NONE,
    TOUCH_MASK_CONTACTAREA,
};

use crate::display::Handle;
use crate::input::InputError;
use crate::pointer::shows;
use crate::presence;

/// Frames of touch input are sent this often while fingers are down.
const FRAME: Duration = Duration::from_millis(16);
/// At most this many fingers.
const MAX_CONTACTS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// One frame: where every finger is, then a pause before the next frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub contacts: Vec<(Phase, Point)>,
    pub then: Duration,
}

fn frames_between(from: &[Point], to: &[Point], over: Duration) -> Vec<Frame> {
    let n = (over.as_millis() / FRAME.as_millis()).max(1) as i32;
    (1..=n)
        .map(|i| Frame {
            contacts: from
                .iter()
                .zip(to)
                .map(|(a, b)| {
                    (
                        Phase::Move,
                        Point {
                            x: a.x + (b.x - a.x) * i / n,
                            y: a.y + (b.y - a.y) * i / n,
                        },
                    )
                })
                .collect(),
            then: FRAME,
        })
        .collect()
}

fn path(points: &[Vec<Point>]) -> Vec<Frame> {
    let mut f = vec![Frame {
        contacts: points[0].iter().map(|&p| (Phase::Down, p)).collect(),
        then: FRAME,
    }];
    for w in points.windows(2) {
        f.extend(frames_between(&w[0], &w[1], FRAME * 2));
    }
    let last = points.last().unwrap();
    f.push(Frame {
        contacts: last.iter().map(|&p| (Phase::Up, p)).collect(),
        then: Duration::ZERO,
    });
    f
}

pub fn tap(at: Point) -> Vec<Frame> {
    vec![
        Frame {
            contacts: vec![(Phase::Down, at)],
            then: Duration::from_millis(50),
        },
        Frame {
            contacts: vec![(Phase::Up, at)],
            then: Duration::ZERO,
        },
    ]
}

pub fn long_press(at: Point, hold: Duration) -> Vec<Frame> {
    let mut f = vec![Frame {
        contacts: vec![(Phase::Down, at)],
        then: FRAME,
    }];
    f.extend(frames_between(&[at], &[at], hold));
    f.push(Frame {
        contacts: vec![(Phase::Up, at)],
        then: Duration::ZERO,
    });
    f
}

pub fn swipe(from: Point, to: Point, over: Duration) -> Vec<Frame> {
    let mut f = vec![Frame {
        contacts: vec![(Phase::Down, from)],
        then: FRAME,
    }];
    f.extend(frames_between(&[from], &[to], over));
    f.push(Frame {
        contacts: vec![(Phase::Up, to)],
        then: Duration::ZERO,
    });
    f
}

/// Two fingers on a horizontal line through `center`, from `from_span`
/// apart to `to_span` apart (spreading zooms in, closing zooms out).
pub fn pinch(center: Point, from_span: i32, to_span: i32, over: Duration) -> Vec<Frame> {
    let pair = |span: i32| {
        vec![
            Point {
                x: center.x - span / 2,
                y: center.y,
            },
            Point {
                x: center.x + span / 2,
                y: center.y,
            },
        ]
    };
    let n = (over.as_millis() / FRAME.as_millis()).max(2) as i32;
    let steps: Vec<Vec<Point>> = (0..=n)
        .map(|i| pair(from_span + (to_span - from_span) * i / n))
        .collect();
    path(&steps)
}

/// Two fingers `radius` from `center`, turning by `degrees` (positive is
/// clockwise on screen).
pub fn rotate(center: Point, radius: i32, degrees: f64, over: Duration) -> Vec<Frame> {
    let n = (over.as_millis() / FRAME.as_millis()).max(2) as i32;
    let at = |angle: f64| {
        let (s, c) = angle.to_radians().sin_cos();
        let dx = (c * radius as f64).round() as i32;
        let dy = (s * radius as f64).round() as i32;
        vec![
            Point {
                x: center.x - dx,
                y: center.y - dy,
            },
            Point {
                x: center.x + dx,
                y: center.y + dy,
            },
        ]
    };
    let steps: Vec<Vec<Point>> = (0..=n).map(|i| at(degrees * i as f64 / n as f64)).collect();
    path(&steps)
}

fn info(id: usize, phase: Phase, at: Point) -> POINTER_TYPE_INFO {
    let mut flags = match phase {
        Phase::Down => POINTER_FLAG_DOWN.0 | POINTER_FLAG_INRANGE.0 | POINTER_FLAG_INCONTACT.0,
        Phase::Move => POINTER_FLAG_UPDATE.0 | POINTER_FLAG_INRANGE.0 | POINTER_FLAG_INCONTACT.0,
        Phase::Up => POINTER_FLAG_UP.0,
    };
    if id == 0 {
        flags |= POINTER_FLAG_PRIMARY.0;
    }
    POINTER_TYPE_INFO {
        r#type: PT_TOUCH,
        Anonymous: POINTER_TYPE_INFO_0 {
            touchInfo: POINTER_TOUCH_INFO {
                pointerInfo: POINTER_INFO {
                    pointerType: PT_TOUCH,
                    pointerId: id as u32,
                    pointerFlags: POINTER_FLAGS(flags),
                    ptPixelLocation: POINT { x: at.x, y: at.y },
                    ..Default::default()
                },
                touchFlags: TOUCH_FLAG_NONE,
                touchMask: TOUCH_MASK_CONTACTAREA,
                rcContact: RECT {
                    left: at.x - 2,
                    top: at.y - 2,
                    right: at.x + 2,
                    bottom: at.y + 2,
                },
                ..Default::default()
            },
        },
    }
}

/// The synthetic device, with the fingers it has down; lifts them and
/// destroys itself on drop.
struct Device {
    handle: HSYNTHETICPOINTERDEVICE,
    down: Vec<Option<Point>>,
}

impl Device {
    fn new() -> Result<Self, InputError> {
        // SAFETY: creates a device we own and destroy in Drop.
        let handle = unsafe {
            CreateSyntheticPointerDevice(PT_TOUCH, MAX_CONTACTS as u32, POINTER_FEEDBACK_DEFAULT)
        }
        .map_err(|_| InputError::Blocked)?;
        Ok(Self {
            handle,
            down: vec![None; MAX_CONTACTS],
        })
    }

    fn inject(&mut self, contacts: &[(Phase, Point)]) -> Result<(), InputError> {
        let infos: Vec<POINTER_TYPE_INFO> = contacts
            .iter()
            .enumerate()
            .map(|(id, &(phase, at))| info(id, phase, at))
            .collect();
        // SAFETY: a valid slice of fully initialised structures.
        unsafe { InjectSyntheticPointerInput(self.handle, &infos) }
            .map_err(|_| InputError::Blocked)?;
        for (id, &(phase, at)) in contacts.iter().enumerate() {
            self.down[id] = (phase != Phase::Up).then_some(at);
        }
        Ok(())
    }

    fn lift(&mut self) {
        let up: Vec<(Phase, Point)> = self
            .down
            .iter()
            .map_while(|d| d.map(|p| (Phase::Up, p)))
            .collect();
        if !up.is_empty() {
            let _ = self.inject(&up);
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.lift();
        // SAFETY: the handle came from CreateSyntheticPointerDevice.
        unsafe { DestroySyntheticPointerDevice(self.handle) };
    }
}

/// Runs touch `frames` in `window` (in front); `also` lists other windows a
/// finger may come down on.
pub fn gesture(
    window: Handle,
    also: &[Handle],
    frames: &[Frame],
    halt: Mark,
) -> Result<(), InputError> {
    // SAFETY: plain query.
    if unsafe { GetForegroundWindow() }.0 as isize != window.0 {
        return Err(InputError::NotInFront);
    }
    if frames.iter().any(|f| f.contacts.len() > MAX_CONTACTS) {
        return Err(InputError::Blocked);
    }
    let mut saved = POINT::default();
    // SAFETY: plain query.
    let _ = unsafe { GetCursorPos(&mut saved) };
    let started = presence::now();
    let allowed: Vec<Handle> = std::iter::once(window)
        .chain(also.iter().copied())
        .collect();
    let result = (|| {
        let mut device = Device::new()?;
        for f in frames {
            if halt.stopped() {
                return Err(InputError::Stopped);
            }
            if presence::active_since(started) {
                return Err(InputError::TookOver);
            }
            for &(phase, at) in &f.contacts {
                if phase == Phase::Down && !shows(&allowed, at) {
                    return Err(InputError::Covered);
                }
            }
            device.inject(&f.contacts)?;
            std::thread::sleep(f.then);
        }
        Ok(())
    })();
    if presence::active_since(started) {
        return Err(InputError::TookOver);
    }
    // SAFETY: puts the cursor back where the person left it.
    let _ = unsafe { SetCursorPos(saved.x, saved.y) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_and_last(f: &[Frame]) -> (Phase, Phase) {
        (f[0].contacts[0].0, f.last().unwrap().contacts[0].0)
    }

    #[test]
    fn every_gesture_starts_down_and_ends_up() {
        let c = Point { x: 400, y: 300 };
        for f in [
            tap(c),
            long_press(c, Duration::from_millis(600)),
            swipe(c, Point { x: 600, y: 300 }, Duration::from_millis(200)),
            pinch(c, 100, 300, Duration::from_millis(300)),
            rotate(c, 80, 90.0, Duration::from_millis(300)),
        ] {
            assert_eq!(first_and_last(&f), (Phase::Down, Phase::Up));
            let fingers = f[0].contacts.len();
            assert!(f.iter().all(|x| x.contacts.len() == fingers));
        }
    }

    #[test]
    fn pinch_and_rotate_move_two_fingers_as_asked() {
        let c = Point { x: 400, y: 300 };
        let p = pinch(c, 100, 300, Duration::from_millis(300));
        let span = |f: &Frame| f.contacts[1].1.x - f.contacts[0].1.x;
        assert_eq!(span(&p[0]), 100);
        assert_eq!(span(p.last().unwrap()), 300);
        let r = rotate(c, 80, 90.0, Duration::from_millis(300));
        let end = &r.last().unwrap().contacts;
        // After a quarter turn the fingers are above and below the centre.
        assert_eq!((end[0].1.x, end[0].1.y), (400, 220));
        assert_eq!((end[1].1.x, end[1].1.y), (400, 380));
    }

    #[test]
    fn a_long_press_keeps_sending_frames_while_held() {
        let f = long_press(Point { x: 1, y: 1 }, Duration::from_millis(640));
        assert!(f.len() >= 40, "{}", f.len());
        assert!(
            f[1..f.len() - 1]
                .iter()
                .all(|x| x.contacts[0].0 == Phase::Move)
        );
    }
}
