//! Geometry in physical virtual-desktop pixels. Buddy runs Per-Monitor-V2 DPI
//! aware, so capture, UI Automation and input all use this one space and no
//! value is ever converted between scaled and physical units.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A rectangle: `x`/`y` is the top-left pixel; `w`/`h` are never negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            x,
            y,
            w: if w < 0 { 0 } else { w },
            h: if h < 0 { 0 } else { h },
        }
    }

    /// From Win32 left/top/right/bottom (right and bottom exclusive).
    pub const fn from_ltrb(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self::new(l, t, r.saturating_sub(l), b.saturating_sub(t))
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }
    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub const fn area(self) -> i64 {
        self.w as i64 * self.h as i64
    }
    pub const fn center(self) -> Point {
        Point {
            x: self.x + self.w / 2,
            y: self.y + self.h / 2,
        }
    }
    pub const fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.right() && p.y < self.bottom()
    }
    pub const fn contains_rect(self, o: Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.right() <= self.right() && o.bottom() <= self.bottom()
    }

    pub fn intersect(self, o: Rect) -> Option<Rect> {
        let r = Rect::from_ltrb(
            self.x.max(o.x),
            self.y.max(o.y),
            self.right().min(o.right()),
            self.bottom().min(o.bottom()),
        );
        (!r.is_empty()).then_some(r)
    }

    pub const fn offset(self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// True when every edge is within `tol` pixels of `o`.
    pub const fn near(self, o: Rect, tol: i32) -> bool {
        (self.x - o.x).abs() <= tol
            && (self.y - o.y).abs() <= tol
            && (self.right() - o.right()).abs() <= tol
            && (self.bottom() - o.bottom()).abs() <= tol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basics() {
        let r = Rect::from_ltrb(10, 20, 30, 60);
        assert_eq!(r, Rect::new(10, 20, 20, 40));
        assert_eq!((r.right(), r.bottom(), r.area()), (30, 60, 800));
        assert_eq!(r.center(), Point { x: 20, y: 40 });
        assert!(r.contains(Point { x: 10, y: 20 }));
        assert!(
            !r.contains(Point { x: 30, y: 20 }),
            "right edge is exclusive"
        );
        assert!(Rect::new(0, 0, -5, 3).is_empty());
        assert!(Rect::from_ltrb(5, 5, 1, 1).is_empty());
    }

    #[test]
    fn intersection_handles_negative_origins() {
        // A monitor left of the primary has negative x.
        let left_monitor = Rect::new(-1920, 0, 1920, 1080);
        let window = Rect::new(-100, 50, 300, 200);
        assert_eq!(
            left_monitor.intersect(window),
            Some(Rect::new(-100, 50, 100, 200))
        );
        assert_eq!(
            left_monitor.intersect(Rect::new(0, 0, 10, 10)),
            None,
            "touching is not overlapping"
        );
    }

    #[test]
    fn near_and_contains_rect() {
        let a = Rect::new(100, 100, 50, 20);
        assert!(a.near(Rect::new(101, 99, 50, 21), 2));
        assert!(!a.near(Rect::new(103, 100, 50, 20), 2));
        assert!(Rect::new(0, 0, 200, 200).contains_rect(a));
        assert!(!a.contains_rect(Rect::new(0, 0, 200, 200)));
    }
}
