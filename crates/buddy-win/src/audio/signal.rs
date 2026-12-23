//! Small signal measurements used to check audio on real devices: levels,
//! the strength of one frequency, loudness over time and the delay between
//! two recordings.

/// Root mean square of 16-bit samples, as a fraction of full scale (0..1).
pub fn rms(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return 0.0;
    }
    let sum: f64 = pcm.iter().map(|&s| (f64::from(s) / 32768.0).powi(2)).sum();
    (sum / pcm.len() as f64).sqrt()
}

/// Every sample within ±2 (-84 dBFS): digital silence. No microphone's own
/// noise is that quiet, so it means a mute (the device, Windows' privacy
/// switch, a driver starting up, or communications processing gating noise).
pub fn is_digital_silence(pcm: &[i16]) -> bool {
    pcm.iter().all(|&x| x.unsigned_abs() <= 2)
}

/// A level in dB relative to full scale; floored at -120.
pub fn dbfs(level: f64) -> f64 {
    if level <= 1e-6 {
        -120.0
    } else {
        20.0 * level.log10()
    }
}

/// A sine wave: `secs` long at `amplitude` (fraction of full scale).
pub fn tone(rate: u32, freq: f64, secs: f64, amplitude: f64) -> Vec<i16> {
    let n = (secs * f64::from(rate)) as usize;
    (0..n)
        .map(|i| {
            let t = i as f64 / f64::from(rate);
            (amplitude * 32767.0 * (2.0 * std::f64::consts::PI * freq * t).sin()) as i16
        })
        .collect()
}

/// Amplitude (fraction of full scale) of the `freq` component (Goertzel).
pub fn amplitude_at(pcm: &[i16], rate: u32, freq: f64) -> f64 {
    if pcm.is_empty() {
        return 0.0;
    }
    let w = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in pcm {
        let s = f64::from(x) / 32768.0 + coeff * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    2.0 * power.max(0.0).sqrt() / pcm.len() as f64
}

/// Loudness over time: RMS of consecutive blocks of `block` samples.
pub fn envelope(pcm: &[i16], block: usize) -> Vec<f64> {
    pcm.chunks_exact(block.max(1)).map(rms).collect()
}

/// The shift of `b` (in blocks, 0..=max_lag) that best matches `a`, with its
/// Pearson correlation (-1..1). `b` is assumed to lag `a` (an echo).
pub fn best_lag(a: &[f64], b: &[f64], max_lag: usize) -> (usize, f64) {
    let mut best = (0, f64::MIN);
    for lag in 0..=max_lag.min(b.len().saturating_sub(2)) {
        let n = a.len().min(b.len() - lag);
        if n < 3 {
            break;
        }
        let r = pearson(&a[..n], &b[lag..lag + n]);
        if r > best.1 {
            best = (lag, r);
        }
    }
    if best.1 == f64::MIN { (0, 0.0) } else { best }
}

fn pearson(x: &[f64], y: &[f64]) -> f64 {
    let n = x.len() as f64;
    let (mx, my) = (x.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (a, b) in x.iter().zip(y) {
        sxy += (a - mx) * (b - my);
        sxx += (a - mx).powi(2);
        syy += (b - my).powi(2);
    }
    if sxx <= 0.0 || syy <= 0.0 {
        0.0
    } else {
        sxy / (sxx * syy).sqrt()
    }
}

/// How much of a played signal comes back in a recording (echo).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EchoFit {
    /// Delay of the echo, in blocks.
    pub lag: usize,
    /// Echo power relative to the played power (0..); -10·log10 of it is the
    /// echo return loss in dB.
    pub gain: f64,
    /// Power in the recording that doesn't follow the played signal (noise).
    pub noise: f64,
    /// Correlation of the two powers at `lag`: how sure the fit is.
    pub corr: f64,
}

/// Fits `mic² = gain·played² + noise` over block envelopes, at the lag that
/// fits best. Background noise lands in `noise`, not in `gain`, so a noisy
/// room doesn't look like echo.
pub fn echo_fit(played: &[f64], mic: &[f64], max_lag: usize) -> EchoFit {
    let p: Vec<f64> = played.iter().map(|v| v * v).collect();
    let m: Vec<f64> = mic.iter().map(|v| v * v).collect();
    let mut best = EchoFit {
        lag: 0,
        gain: 0.0,
        noise: 0.0,
        corr: f64::MIN,
    };
    for lag in 0..=max_lag {
        if m.len() <= lag {
            break;
        }
        let n = p.len().min(m.len() - lag);
        if n < 3 {
            break;
        }
        let (x, y) = (&p[..n], &m[lag..lag + n]);
        let corr = pearson(x, y);
        if corr > best.corr {
            let nf = n as f64;
            let (mx, my) = (x.iter().sum::<f64>() / nf, y.iter().sum::<f64>() / nf);
            let sxy: f64 = x.iter().zip(y).map(|(a, b)| (a - mx) * (b - my)).sum();
            let sxx: f64 = x.iter().map(|a| (a - mx).powi(2)).sum();
            let gain = if sxx > 0.0 { (sxy / sxx).max(0.0) } else { 0.0 };
            best = EchoFit {
                lag,
                gain,
                noise: (my - gain * mx).max(0.0),
                corr,
            };
        }
    }
    if best.corr == f64::MIN {
        best.corr = 0.0;
    }
    best
}

/// The value below which `q` (0..1) of `xs` lie.
pub fn quantile(xs: &[f64], q: f64) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(rms(&[]), 0.0);
        let full = tone(16_000, 1000.0, 1.0, 1.0);
        assert!(
            (dbfs(rms(&full)) + 3.01).abs() < 0.05,
            "a full-scale sine is -3 dBFS"
        );
        assert!((dbfs(0.1) + 20.0).abs() < 1e-9);
        assert_eq!(dbfs(0.0), -120.0);
    }

    #[test]
    fn one_frequency_is_measured_and_its_neighbours_are_not() {
        let t = tone(16_000, 1000.0, 0.02, 0.05);
        assert!((amplitude_at(&t, 16_000, 1000.0) - 0.05).abs() < 0.002);
        assert!(amplitude_at(&t, 16_000, 1300.0) < 0.005);
        // The same tone read at the wrong rate looks like another frequency:
        // what playing at the wrong rate would do.
        assert!(amplitude_at(&t, 24_000, 1000.0) < 0.01);
    }

    #[test]
    fn the_delay_of_an_echo_is_found() {
        // A loudness pattern and a quieter copy 7 blocks later, plus noise.
        let mut x = 12345u32;
        let mut rnd = || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            f64::from(x >> 16) / 65536.0
        };
        let a: Vec<f64> = (0..300).map(|_| rnd()).collect();
        let mut b = vec![0.0; 7];
        b.extend(a.iter().map(|v| 0.2 * v));
        let b: Vec<f64> = b.iter().map(|v| v + 0.02 * rnd()).collect();
        let (lag, r) = best_lag(&a, &b, 30);
        assert_eq!(lag, 7);
        assert!(r > 0.9, "{r}");
        // Unrelated signals don't correlate.
        let c: Vec<f64> = (0..300).map(|_| rnd()).collect();
        assert!(best_lag(&a, &c, 30).1 < 0.3);
    }

    #[test]
    fn echo_is_separated_from_background_noise() {
        let mut x = 99u32;
        let mut rnd = || {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            f64::from(x >> 16) / 65536.0
        };
        // Speech-like loudness, an echo 20 dB down (power x0.01) 5 blocks
        // late, on top of steady noise about as loud as the echo (power
        // 0.0002; the echo averages 0.00023 while the speech plays).
        let played: Vec<f64> = (0..400)
            .map(|i| 0.3 * rnd() * f64::from((i / 7) % 2))
            .collect();
        let mut mic = vec![0.1; 5];
        mic.extend(
            played
                .iter()
                .map(|v| (0.01 * v * v + 0.0002 * (0.9 + 0.2 * rnd())).sqrt()),
        );
        let f = echo_fit(&played, &mic, 20);
        assert_eq!(f.lag, 5);
        assert!((10.0 * f.gain.log10() + 20.0).abs() < 1.5, "{f:?}");
        assert!((f.noise - 0.0002).abs() < 0.00004, "{f:?}");
        // No echo at all: the gain is ~0, the fit is not confident.
        let quiet: Vec<f64> = (0..405)
            .map(|_| (0.0002 * (0.9 + 0.2 * rnd())).sqrt())
            .collect();
        let g = echo_fit(&played, &quiet, 20);
        assert!(
            g.corr < 0.3 && 10.0 * g.gain.max(1e-12).log10() < -30.0,
            "{g:?}"
        );
    }

    #[test]
    fn digital_silence_includes_dither_but_not_a_quiet_room() {
        assert!(is_digital_silence(&[0, 1, -1, 2, -2, 0]));
        // A very quiet room, around -74 dBFS: samples of a few units.
        assert!(!is_digital_silence(&[3, -5, 2, 6, -4, 1]));
    }

    #[test]
    fn quantiles() {
        assert_eq!(quantile(&[3.0, 1.0, 2.0], 0.0), 1.0);
        assert_eq!(quantile(&[3.0, 1.0, 2.0], 1.0), 3.0);
        assert_eq!(quantile(&[3.0, 1.0, 2.0], 0.5), 2.0);
    }
}
