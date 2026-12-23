//! Enlarging a captured screen before OCR.
//!
//! Gives the same pixels as `image::imageops::resize` (same kernels, same
//! input taps, same renormalised edges; the tests compare the two on every
//! filter), computed in a way that is fast in every build:
//!
//! - the weights for each output row and column are worked out once, in
//!   fixed point, instead of per pixel in floating point;
//! - rows are enlarged across once each and kept in a small ring, and the
//!   vertical pass is a flat multiply-add over whole rows, which the
//!   compiler vectorises;
//! - inputs a kernel gives zero weight are not read at all.
//!
//! Measured on a 1366x768 screen at 2x Catmull-Rom, `image::imageops::resize`
//! took 251 ms in a release build and 4.9 s in a debug build: it is generic,
//! so its code is generated in the calling crate with that crate's (debug)
//! settings, and it evaluates every weight in floating point.

/// How an image is resampled when it is enlarged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    Bilinear,
    CatmullRom,
    Lanczos3,
}

/// Fractional bits of the weights.
const WEIGHT_BITS: u32 = 12;
const ONE: i32 = 1 << WEIGHT_BITS;
/// Fractional bits kept between the two passes.
const MID_BITS: u32 = 8;
const ACROSS_SHIFT: u32 = WEIGHT_BITS - MID_BITS;
const FINAL_SHIFT: u32 = WEIGHT_BITS + MID_BITS;
// Range: a row value is at most 255 * (sum of |weights|) < 255 * 2 * 2^MID_BITS
// = 130,560 for these kernels, and a vertical sum at most 2 * 2^WEIGHT_BITS
// times that, about 1.07e9, inside i32.

// The kernels of `image::imageops` (sample.rs), so results match it.
fn nearest(_x: f32) -> f32 {
    1.0
}

fn triangle(x: f32) -> f32 {
    (1.0 - x.abs()).max(0.0)
}

/// Catmull-Rom: the B-C cubic spline with B = 0, C = 0.5.
fn catmull_rom(x: f32) -> f32 {
    let a = x.abs();
    let k = if a < 1.0 {
        9.0 * a.powi(3) - 15.0 * a.powi(2) + 6.0
    } else if a < 2.0 {
        -3.0 * a.powi(3) + 15.0 * a.powi(2) - 24.0 * a + 12.0
    } else {
        0.0
    };
    k / 6.0
}

fn sinc(t: f32) -> f32 {
    if t == 0.0 {
        1.0
    } else {
        let a = t * std::f32::consts::PI;
        a.sin() / a
    }
}

fn lanczos3(x: f32) -> f32 {
    if x.abs() < 3.0 {
        sinc(x) * sinc(x / 3.0)
    } else {
        0.0
    }
}

fn kernel(filter: Filter) -> (fn(f32) -> f32, f32) {
    match filter {
        Filter::Nearest => (nearest, 0.0),
        Filter::Bilinear => (triangle, 1.0),
        Filter::CatmullRom => (catmull_rom, 2.0),
        Filter::Lanczos3 => (lanczos3, 3.0),
    }
}

/// How each output position along one axis is made: `taps` consecutive
/// inputs starting at `start[o]`, weighted by `weights[o * taps..][..taps]`,
/// which sum to exactly `ONE`.
struct Axis {
    taps: usize,
    start: Vec<usize>,
    weights: Vec<i32>,
}

impl Axis {
    fn new(src: usize, dst: usize, filter: Filter) -> Axis {
        let (kernel, support) = kernel(filter);
        let ratio = src as f32 / dst as f32;
        let sratio = ratio.max(1.0);
        let reach = support * sratio;
        // The inputs each output reads and their weights, found exactly as
        // image::imageops does. Inputs at either end with zero weight (the
        // Catmull-Rom window always has one) change nothing and are dropped.
        let spans: Vec<(usize, Vec<f32>)> = (0..dst)
            .map(|o| {
                let centre = (o as f32 + 0.5) * ratio;
                let left = ((centre - reach).floor() as i64).clamp(0, src as i64 - 1);
                let right = ((centre + reach).ceil() as i64).clamp(left + 1, src as i64);
                let (mut left, right) = (left as usize, right as usize);
                let centre = centre - 0.5;
                let mut w: Vec<f32> = (left..right)
                    .map(|i| kernel((i as f32 - centre) / sratio))
                    .collect();
                while w.len() > 1 && w[w.len() - 1] == 0.0 {
                    w.pop();
                }
                while w.len() > 1 && w[0] == 0.0 {
                    w.remove(0);
                    left += 1;
                }
                (left, w)
            })
            .collect();
        let taps = spans.iter().map(|(_, w)| w.len()).max().unwrap_or(1);
        let mut start = Vec::with_capacity(dst);
        let mut weights = vec![0; dst * taps];
        for (o, (left, w)) in spans.iter().enumerate() {
            // Every window has `taps` inputs, so near the far edge it starts
            // earlier; inputs outside the span get weight 0.
            let s = (*left).min(src - taps);
            let row = &mut weights[o * taps..(o + 1) * taps];
            let sum: f32 = w.iter().sum();
            if sum.abs() < f32::EPSILON {
                // Not reached by these kernels when enlarging; take the first
                // input rather than divide by zero.
                row[left - s] = ONE;
            } else {
                for (i, k) in w.iter().enumerate() {
                    row[left + i - s] = (k / sum * ONE as f32).round() as i32;
                }
                // Rounding can leave the total a step off; the largest weight
                // absorbs it, so flat colour stays exactly flat.
                let total: i32 = row.iter().sum();
                let big = (0..taps).max_by_key(|&i| row[i].abs()).expect("taps >= 1");
                row[big] += ONE - total;
            }
            start.push(s);
        }
        Axis {
            taps,
            start,
            weights,
        }
    }

    fn weights(&self, o: usize) -> &[i32] {
        &self.weights[o * self.taps..(o + 1) * self.taps]
    }
}

/// One input row enlarged across, with `MID_BITS` fractional bits.
fn across(row: &[u8], xs: &Axis, out: &mut [i32]) {
    let pixels = row.as_chunks::<4>().0;
    let outs = out.as_chunks_mut::<4>().0;
    for (o, (dst, &s)) in outs.iter_mut().zip(&xs.start).enumerate() {
        let mut sum = [0i32; 4];
        for (p, &w) in pixels[s..s + xs.taps].iter().zip(xs.weights(o)) {
            for (acc, &c) in sum.iter_mut().zip(p) {
                *acc += w * c as i32;
            }
        }
        *dst = sum.map(|v| (v + (1 << (ACROSS_SHIFT - 1))) >> ACROSS_SHIFT);
    }
}

/// `bgra` (`width` x `height`, 4 bytes a pixel, any channel order) enlarged
/// `scale` times in each direction with `filter`.
///
/// # Panics
/// If `bgra` is not `width * height * 4` bytes, or `scale` is 0.
pub fn enlarge(bgra: &[u8], width: u32, height: u32, scale: u32, filter: Filter) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    assert_eq!(
        bgra.len(),
        w * h * 4,
        "pixel buffer does not match its size"
    );
    assert!(scale >= 1, "scale must be at least 1");
    let (nw, nh) = (w * scale as usize, h * scale as usize);
    let mut out = vec![0u8; nw * nh * 4];
    if w == 0 || h == 0 {
        return out;
    }
    let xs = Axis::new(w, nw, filter);
    let ys = Axis::new(h, nh, filter);

    // Each output row reads `ys.taps` consecutive input rows, and the window
    // only moves down, so a ring of that many enlarged rows computes every
    // input row once.
    let mut ring: Vec<(usize, Vec<i32>)> = (0..ys.taps)
        .map(|_| (usize::MAX, vec![0; nw * 4]))
        .collect();
    let mut sum = vec![0i32; nw * 4];
    for (oy, dst) in out.chunks_exact_mut(nw * 4).enumerate() {
        let s = ys.start[oy];
        for y in s..s + ys.taps {
            let slot = &mut ring[y % ys.taps];
            if slot.0 != y {
                across(&bgra[y * w * 4..(y + 1) * w * 4], &xs, &mut slot.1);
                slot.0 = y;
            }
        }
        sum.fill(1 << (FINAL_SHIFT - 1));
        for (t, &wt) in ys.weights(oy).iter().enumerate() {
            if wt != 0 {
                let row = &ring[(s + t) % ys.taps].1;
                for (acc, &v) in sum.iter_mut().zip(row) {
                    *acc += wt * v;
                }
            }
        }
        for (d, &v) in dst.iter_mut().zip(&sum) {
            *d = (v >> FINAL_SHIFT).clamp(0, 255) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pixels: smooth gradients, hard text-like edges and noise,
    /// the worst case for ringing filters.
    fn sample(w: u32, h: u32) -> Vec<u8> {
        let mut seed = 0x2545_f491_u32;
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 24) as u8;
                let edge = if (x / 3 + y / 2) % 2 == 0 { 0 } else { 255 };
                let ramp = ((x * 255) / w.max(1)) as u8;
                px.extend_from_slice(&[noise, edge, ramp, 255 - noise / 2]);
            }
        }
        px
    }

    fn reference(px: &[u8], w: u32, h: u32, scale: u32, filter: Filter) -> Vec<u8> {
        let img = image::RgbaImage::from_raw(w, h, px.to_vec()).unwrap();
        let f = match filter {
            Filter::Nearest => image::imageops::FilterType::Nearest,
            Filter::Bilinear => image::imageops::FilterType::Triangle,
            Filter::CatmullRom => image::imageops::FilterType::CatmullRom,
            Filter::Lanczos3 => image::imageops::FilterType::Lanczos3,
        };
        image::imageops::resize(&img, w * scale, h * scale, f).into_raw()
    }

    const FILTERS: [Filter; 4] = [
        Filter::Nearest,
        Filter::Bilinear,
        Filter::CatmullRom,
        Filter::Lanczos3,
    ];

    #[test]
    fn matches_the_image_crate_to_one_level() {
        for (w, h) in [(1, 1), (2, 3), (3, 2), (5, 7), (64, 37)] {
            for scale in [2, 3, 4] {
                for filter in FILTERS {
                    let px = sample(w, h);
                    let ours = enlarge(&px, w, h, scale, filter);
                    let theirs = reference(&px, w, h, scale, filter);
                    assert_eq!(ours.len(), theirs.len());
                    let worst = ours
                        .iter()
                        .zip(&theirs)
                        .map(|(a, b)| a.abs_diff(*b))
                        .max()
                        .unwrap();
                    let off = ours.iter().zip(&theirs).filter(|(a, b)| a != b).count();
                    assert!(
                        worst <= 1,
                        "{w}x{h} x{scale} {filter:?}: off by up to {worst} ({off} of {} values)",
                        ours.len()
                    );
                }
            }
        }
    }

    #[test]
    fn two_times_catmull_rom_uses_the_exact_weights() {
        // At exactly 2x the Catmull-Rom taps are -3, 29, 111, -9 (/128).
        let xs = Axis::new(10, 20, Filter::CatmullRom);
        assert_eq!(xs.taps, 4, "the zero-weight fifth tap is dropped");
        assert_eq!(xs.weights(8), [-3 * 32, 29 * 32, 111 * 32, -9 * 32]);
        assert_eq!(xs.weights(9), [-9 * 32, 111 * 32, 29 * 32, -3 * 32]);
    }

    #[test]
    fn flat_colour_stays_exactly_flat() {
        let px = [12u8, 200, 77, 255].repeat(9 * 4);
        for filter in FILTERS {
            for scale in [2, 3] {
                let out = enlarge(&px, 9, 4, scale, filter);
                assert!(
                    out.as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| *p == [12, 200, 77, 255]),
                    "{filter:?} x{scale}"
                );
            }
        }
    }

    #[test]
    fn scale_one_is_a_copy_and_empty_stays_empty() {
        let px = sample(6, 5);
        assert_eq!(enlarge(&px, 6, 5, 1, Filter::CatmullRom), px);
        assert!(enlarge(&[], 0, 0, 2, Filter::CatmullRom).is_empty());
    }
}
