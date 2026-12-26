//! Set-of-marks: the screenshot with each control boxed and numbered, so a
//! vision model can say "click 7" instead of guessing coordinates.

use buddy_core::Rect;
use buddy_win::Frame;
use image::{Rgba, RgbaImage};

use crate::select::Element;

/// Dark enough that white digits on them stay readable.
const PALETTE: [[u8; 3]; 8] = [
    [220, 38, 38],
    [37, 99, 235],
    [22, 128, 61],
    [126, 34, 206],
    [194, 65, 12],
    [15, 118, 110],
    [190, 24, 93],
    [133, 77, 14],
];

/// 5×7 digits, one byte per row, high bit on the left.
const DIGITS: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
    ],
    [
        0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ],
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ],
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ],
];

/// The frame as an RGBA image (captures are BGRA).
pub fn to_image(frame: &Frame) -> RgbaImage {
    let mut rgba = frame.bgra.clone();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    RgbaImage::from_raw(frame.width, frame.height, rgba).expect("frame size matches its buffer")
}

fn fill(img: &mut RgbaImage, r: Rect, color: Rgba<u8>) {
    let (w, h) = (img.width() as i32, img.height() as i32);
    for y in r.y.max(0)..r.bottom().min(h) {
        for x in r.x.max(0)..r.right().min(w) {
            img.put_pixel(x as u32, y as u32, color);
        }
    }
}

fn outline(img: &mut RgbaImage, r: Rect, t: i32, color: Rgba<u8>) {
    fill(img, Rect::new(r.x, r.y, r.w, t), color);
    fill(img, Rect::new(r.x, r.bottom() - t, r.w, t), color);
    fill(img, Rect::new(r.x, r.y, t, r.h), color);
    fill(img, Rect::new(r.right() - t, r.y, t, r.h), color);
}

/// Size of a number's tag at `scale` (glyph pixel size).
fn tag_size(id: u32, scale: i32) -> (i32, i32) {
    let digits = id.to_string().len() as i32;
    (digits * 6 * scale + scale * 2, 7 * scale + scale * 2)
}

fn draw_number(img: &mut RgbaImage, id: u32, at: (i32, i32), scale: i32, bg: Rgba<u8>) {
    let (tw, th) = tag_size(id, scale);
    fill(img, Rect::new(at.0, at.1, tw, th), bg);
    let white = Rgba([255, 255, 255, 255]);
    for (i, ch) in id.to_string().bytes().enumerate() {
        let glyph = DIGITS[(ch - b'0') as usize];
        let gx = at.0 + scale + i as i32 * 6 * scale;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if bits & (0b10000 >> col) != 0 {
                    let px = Rect::new(
                        gx + col * scale,
                        at.1 + scale + row as i32 * scale,
                        scale,
                        scale,
                    );
                    fill(img, px, white);
                }
            }
        }
    }
}

/// Where a tag goes: the first of above-left, inside top-left, above-right,
/// inside top-right and below-left that is fully on screen and clear of the
/// tags already drawn. If none is clear, the first that is on screen.
fn tag_position(
    r: Rect,
    (tw, th): (i32, i32),
    (iw, ih): (i32, i32),
    placed: &[Rect],
) -> (i32, i32) {
    let candidates = [
        (r.x, r.y - th),
        (r.x, r.y),
        (r.right() - tw, r.y - th),
        (r.right() - tw, r.y),
        (r.x, r.bottom()),
    ];
    let on_screen = |&(x, y): &(i32, i32)| x >= 0 && y >= 0 && x + tw <= iw && y + th <= ih;
    let clear = |&(x, y): &(i32, i32)| {
        placed
            .iter()
            .all(|p| p.intersect(Rect::new(x, y, tw, th)).is_none())
    };
    candidates
        .iter()
        .find(|c| on_screen(c) && clear(c))
        .or_else(|| candidates.iter().find(|c| on_screen(c)))
        .copied()
        .unwrap_or((
            r.x.clamp(0, (iw - tw).max(0)),
            r.y.clamp(0, (ih - th).max(0)),
        ))
}

/// Draws every element's box and number. `dpi_scale` is the monitor's scale
/// (1.0 at 100 %), so marks keep the same physical size on every display.
pub fn render(frame: &Frame, elements: &[Element], dpi_scale: f32) -> RgbaImage {
    let mut img = to_image(frame);
    let glyph = ((2.0 * dpi_scale).round() as i32).max(2);
    let line = (dpi_scale.round() as i32).max(1) * 2;
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    let mut placed: Vec<Rect> = Vec::with_capacity(elements.len());
    for e in elements {
        let [r, g, b] = PALETTE[(e.id as usize - 1) % PALETTE.len()];
        let color = Rgba([r, g, b, 255]);
        let local = e.rect.offset(-frame.origin.x, -frame.origin.y);
        outline(
            &mut img,
            local,
            line.min(local.w / 2).min(local.h / 2).max(1),
            color,
        );
        let (tw, th) = tag_size(e.id, glyph);
        let tag = tag_position(local, (tw, th), (iw, ih), &placed);
        placed.push(Rect::new(tag.0, tag.1, tw, th));
        draw_number(&mut img, e.id, tag, glyph, color);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::{Point, Role};
    use buddy_win::Actions;
    use std::time::Instant;

    fn frame(w: u32, h: u32) -> Frame {
        Frame {
            width: w,
            height: h,
            bgra: vec![200; (w * h * 4) as usize],
            origin: Point { x: -100, y: 50 },
            captured_at: Instant::now(),
        }
    }

    fn element(id: u32, rect: Rect) -> Element {
        Element {
            id,
            role: Role::Button,
            name: String::new(),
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

    #[test]
    fn colours_are_swapped_and_opaque() {
        let mut f = frame(2, 1);
        f.bgra = vec![1, 2, 3, 0, 10, 20, 30, 0];
        let img = to_image(&f);
        assert_eq!(img.get_pixel(0, 0), &Rgba([3, 2, 1, 255]));
        assert_eq!(img.get_pixel(1, 0), &Rgba([30, 20, 10, 255]));
    }

    #[test]
    fn boxes_land_on_the_element_in_frame_coordinates() {
        let f = frame(400, 300);
        // Screen (0, 150) is frame (100, 100).
        let img = render(&f, &[element(1, Rect::new(0, 150, 80, 40))], 1.0);
        let red = Rgba([220, 38, 38, 255]);
        assert_eq!(img.get_pixel(100, 120), &red, "left edge");
        assert_eq!(img.get_pixel(179, 120), &red, "right edge");
        assert_eq!(img.get_pixel(140, 139), &red, "bottom edge");
        assert_eq!(
            img.get_pixel(140, 120),
            &Rgba([200, 200, 200, 255]),
            "inside stays clear"
        );
        assert_eq!(
            img.get_pixel(99, 120),
            &Rgba([200, 200, 200, 255]),
            "outside stays clear"
        );
    }

    #[test]
    fn tags_of_boxes_sharing_a_corner_do_not_overlap() {
        let placed = [Rect::new(100, 84, 20, 16)];
        // Above-left is taken, so the tag goes inside the box.
        assert_eq!(
            tag_position(Rect::new(100, 100, 80, 30), (20, 16), (400, 300), &placed),
            (100, 100)
        );
        let crowded = [Rect::new(100, 84, 20, 16), Rect::new(100, 100, 20, 16)];
        assert_eq!(
            tag_position(Rect::new(100, 100, 80, 30), (20, 16), (400, 300), &crowded),
            (160, 84)
        );
    }

    #[test]
    fn tags_stay_on_screen_at_the_edges() {
        let f = frame(200, 100);
        let corner = element(123, Rect::new(-100 + 190, 50, 10, 10)); // top-right corner
        let img = render(&f, &[corner], 1.5);
        assert_eq!((img.width(), img.height()), (200, 100));
        let (tw, _) = tag_size(123, 3);
        let [r, g, b] = PALETTE[(123 - 1) % PALETTE.len()];
        let tag = Rgba([r, g, b, 255]);
        // Pushed left so all of it is visible: its top row runs from 200 - tw to 199.
        assert_eq!(img.get_pixel(200 - tw as u32, 0), &tag);
        assert_eq!(img.get_pixel(199, 0), &tag);
        assert_eq!(
            img.get_pixel(200 - tw as u32 - 1, 0),
            &Rgba([200, 200, 200, 255])
        );
    }
}
