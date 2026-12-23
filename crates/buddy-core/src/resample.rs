//! Sample-rate conversion for short clips (a spoken line made offline,
//! played on Buddy's 24 kHz speaker). Windowed-sinc interpolation: each
//! output sample is the band-limited signal evaluated at its exact time,
//! low-passed below the lower of the two rates' Nyquist frequencies, so
//! nothing aliases going down and no images appear going up.

use std::f64::consts::PI;

/// Taps on each side of the output sample, at the lower rate.
const HALF: usize = 24;
/// The pass band ends this far below the lower Nyquist frequency.
const ROLLOFF: f64 = 0.92;

/// `pcm` at `from` Hz, converted to `to` Hz.
pub fn resample(pcm: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || pcm.is_empty() || from == 0 || to == 0 {
        return pcm.to_vec();
    }
    let ratio = f64::from(to) / f64::from(from);
    // Cut-off as a fraction of the input rate.
    let cutoff = ROLLOFF * ratio.min(1.0) * 0.5;
    // Filter half-width, in input samples.
    let width = HALF as f64 / ratio.min(1.0);
    let n_out = (pcm.len() as f64 * ratio).round() as usize;
    let mut out = Vec::with_capacity(n_out);
    for k in 0..n_out {
        let t = k as f64 / ratio;
        let first = (t - width).ceil().max(0.0) as usize;
        let last = ((t + width).floor() as usize).min(pcm.len() - 1);
        let mut acc = 0.0;
        for (i, &s) in pcm.iter().enumerate().take(last + 1).skip(first) {
            let x = i as f64 - t;
            acc += f64::from(s) * kernel(x, cutoff, width);
        }
        out.push(acc.round().clamp(-32768.0, 32767.0) as i16);
    }
    out
}

/// Low-pass sinc at `cutoff` (cycles per input sample), Blackman-windowed
/// over ±`width` input samples.
fn kernel(x: f64, cutoff: f64, width: f64) -> f64 {
    if x.abs() >= width {
        return 0.0;
    }
    let sinc = if x == 0.0 {
        2.0 * cutoff
    } else {
        (2.0 * PI * cutoff * x).sin() / (PI * x)
    };
    let w = (x / width + 1.0) * PI; // 0..2π across the window
    let blackman = 0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos();
    sinc * blackman
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, secs: f64, amp: f64) -> Vec<i16> {
        (0..(f64::from(rate) * secs) as usize)
            .map(|i| (amp * (2.0 * PI * hz * i as f64 / f64::from(rate)).sin()).round() as i16)
            .collect()
    }

    /// Signal-to-error ratio against the ideal tone, ignoring the edges.
    fn snr_db(got: &[i16], want: &[i16]) -> f64 {
        let edge = 200;
        let (mut sig, mut err) = (0.0, 0.0);
        for (g, w) in got[edge..got.len() - edge]
            .iter()
            .zip(&want[edge..want.len() - edge])
        {
            sig += f64::from(*w).powi(2);
            err += (f64::from(*g) - f64::from(*w)).powi(2);
        }
        10.0 * (sig / err.max(1e-9)).log10()
    }

    fn rms(x: &[i16]) -> f64 {
        let edge = 200;
        let x = &x[edge..x.len() - edge];
        (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn speech_band_tones_come_out_as_the_same_tones_at_the_new_rate() {
        for (from, hz) in [
            (16_000, 300.0),
            (16_000, 3400.0),
            (22_050, 1000.0),
            (22_050, 7000.0),
        ] {
            let got = resample(&tone(from, hz, 0.5, 12_000.0), from, 24_000);
            let want = tone(24_000, hz, 0.5, 12_000.0);
            assert_eq!(got.len(), want.len(), "{from} Hz");
            let snr = snr_db(&got, &want);
            assert!(snr > 60.0, "{from} Hz → 24 kHz, {hz} Hz tone: {snr:.1} dB");
        }
    }

    #[test]
    fn going_down_removes_what_the_new_rate_cannot_hold() {
        // 15 kHz is above 24 kHz's 12 kHz Nyquist: it must not fold to 9 kHz.
        let got = resample(&tone(48_000, 15_000.0, 0.5, 12_000.0), 48_000, 24_000);
        let ratio_db = 20.0 * (rms(&got) / (12_000.0 / 2f64.sqrt())).log10();
        assert!(ratio_db < -60.0, "aliased at {ratio_db:.1} dB");
        // While 5 kHz passes untouched.
        let got = resample(&tone(48_000, 5000.0, 0.5, 12_000.0), 48_000, 24_000);
        assert!(snr_db(&got, &tone(24_000, 5000.0, 0.5, 12_000.0)) > 60.0);
    }

    #[test]
    fn same_rate_and_empty_input_are_left_alone() {
        let x = tone(24_000, 440.0, 0.01, 1000.0);
        assert_eq!(resample(&x, 24_000, 24_000), x);
        assert!(resample(&[], 16_000, 24_000).is_empty());
        // Full-scale input does not wrap around: an overflow would show
        // as large negative samples. (Its edges rise as a band-limited step.)
        let loud = vec![i16::MAX; 400];
        let got = resample(&loud, 16_000, 24_000);
        assert!(got.iter().all(|s| *s > 0), "wrapped");
        assert!(got[100..500].iter().all(|s| *s > 32_000));
    }
}
