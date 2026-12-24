//! Reading what Buddy played, from Windows' loopback of its speaker (16 kHz,
//! timed by the device clock), for the acceptance runs. Pure: tested on
//! made-up recordings.
//!
//! The press and release cues (two 40 ms tones) are found by correlation
//! and set aside, so a cue is never taken for Buddy's voice and Buddy's
//! voice is never hidden behind a cue.

use std::time::{Duration, Instant};

use buddy_win::audio::signal::{dbfs, rms, tone};

pub const RATE: u32 = 16_000;
/// Sound is judged in 5 ms blocks.
const BLOCK: usize = 80;
/// Louder than this is sound. Loopback of a silent speaker is digital
/// zero (or nothing at all), so any of Buddy's voice is far above it.
pub const SOUND_DBFS: f64 = -45.0;
/// A found cue must correlate at least this well with the real one.
const CUE_MATCH: f64 = 0.8;

/// Buddy's cue as loopback records it: rising on a press, falling when a
/// turn's end is sent (talk.rs plays them at 24 kHz; the tones are the same).
pub fn cue(rising: bool) -> Vec<i16> {
    let (a, b) = if rising {
        (660.0, 880.0)
    } else {
        (880.0, 660.0)
    };
    let mut c = tone(RATE, a, 0.04, 0.04);
    c.extend(tone(RATE, b, 0.04, 0.04));
    c
}

pub fn cue_len() -> Duration {
    Duration::from_millis(80)
}

fn samples_in(d: Duration) -> usize {
    (d.as_secs_f64() * f64::from(RATE)).round() as usize
}

fn time_of(start: Instant, i: usize) -> Instant {
    start + Duration::from_secs_f64(i as f64 / f64::from(RATE))
}

/// Frames whose stamps stray from the sample count by more than this start
/// a new stretch (real time is re-read); within a stretch, samples are laid
/// one after another as the device clock delivered them.
const DRIFT: Duration = Duration::from_millis(5);

/// What the speaker played, as one continuous stream per stretch of capture.
///
/// Each frame's own time stamp jitters by a millisecond or so; placing
/// frames by it shifts the waveform by up to 16 samples at each frame,
/// which breaks any waveform comparison (measured: Buddy's cue, clean in
/// the recording, never matched). So samples are placed by count from the
/// start of a stretch, and a new stretch begins only at a gap Windows
/// reports or where the count and the stamps part by more than [`DRIFT`].
#[derive(Default)]
pub struct Timeline {
    /// Each frame with the time its first sample is placed at.
    frames: Vec<(Instant, Vec<i16>)>,
    /// The current stretch: its start, and samples since.
    stretch: Option<(Instant, u64)>,
    /// Stretches begun (gaps and drift): for the report.
    pub stretches: u32,
}

impl Timeline {
    pub fn push(&mut self, at: Instant, pcm: Vec<i16>) {
        self.push_frame(at, pcm, false);
    }

    /// A frame stamped `at`; `after_gap` when audio is missing before it.
    pub fn push_frame(&mut self, at: Instant, pcm: Vec<i16>, after_gap: bool) {
        let placed = match self.stretch {
            Some((start, n)) if !after_gap => {
                let by_count = time_of(start, n as usize);
                let off = if at >= by_count {
                    at - by_count
                } else {
                    by_count - at
                };
                (off <= DRIFT).then_some(by_count)
            }
            _ => None,
        };
        let placed = placed.unwrap_or_else(|| {
            self.stretch = Some((at, 0));
            self.stretches += 1;
            at
        });
        if let Some((_, n)) = self.stretch.as_mut() {
            *n += pcm.len() as u64;
        }
        self.frames.push((placed, pcm));
    }

    /// The samples from `from` for `len`, each at its device time; where
    /// nothing was captured (Windows sends nothing while nothing plays),
    /// silence.
    pub fn span(&self, from: Instant, len: Duration) -> Vec<i16> {
        let n = samples_in(len);
        let mut out = vec![0i16; n];
        let to = from + len;
        for (at, pcm) in &self.frames {
            let end = time_of(*at, pcm.len());
            if end <= from || *at >= to {
                continue;
            }
            for (i, &s) in pcm.iter().enumerate() {
                let t = time_of(*at, i);
                if t < from {
                    continue;
                }
                let k = samples_in(t - from);
                if k >= n {
                    break;
                }
                out[k] = s;
            }
        }
        out
    }

    /// Where `template` best matches in [`from`, `to`), if it matches well:
    /// its start, and how well (normalized correlation).
    pub fn find(&self, template: &[i16], from: Instant, to: Instant) -> Option<(Instant, f64)> {
        let x = self.span(from, to.saturating_duration_since(from));
        let t: Vec<f64> = template.iter().map(|&v| f64::from(v)).collect();
        let tt: f64 = t.iter().map(|v| v * v).sum();
        if x.len() < t.len() || tt == 0.0 {
            return None;
        }
        let x: Vec<f64> = x.iter().map(|&v| f64::from(v)).collect();
        // Running energy of the window.
        let mut xx: f64 = x[..t.len()].iter().map(|v| v * v).sum();
        let mut best: Option<(usize, f64)> = None;
        for k in 0..=x.len() - t.len() {
            if k > 0 {
                let out = x[k - 1];
                let inn = x[k + t.len() - 1];
                xx += inn * inn - out * out;
            }
            // Silence can't be a cue (loopback's level depends on the
            // volume, so the bar is absolute, as for sound).
            if dbfs((xx / t.len() as f64).sqrt() / 32768.0) <= SOUND_DBFS {
                continue;
            }
            let dot: f64 = x[k..k + t.len()].iter().zip(&t).map(|(a, b)| a * b).sum();
            let ncc = dot / (xx.max(1e-9) * tt).sqrt();
            if best.is_none_or(|(_, b)| ncc > b) {
                best = Some((k, ncc));
            }
        }
        best.filter(|(_, c)| *c >= CUE_MATCH)
            .map(|(k, c)| (time_of(from, k), c))
    }

    /// Sound blocks in [`from`, `to`), outside `except`: (start, end).
    fn sound(
        &self,
        from: Instant,
        to: Instant,
        except: &[(Instant, Instant)],
    ) -> Vec<(Instant, Instant)> {
        let x = self.span(from, to.saturating_duration_since(from));
        x.chunks(BLOCK)
            .enumerate()
            .filter(|(_, b)| dbfs(rms(b)) > SOUND_DBFS)
            .map(|(i, b)| (time_of(from, i * BLOCK), time_of(from, i * BLOCK + b.len())))
            .filter(|(s, e)| !except.iter().any(|(a, z)| *s < *z && *e > *a))
            .collect()
    }

    /// The start of the first sound in [`from`, `to`), outside `except`.
    pub fn first_sound(
        &self,
        from: Instant,
        to: Instant,
        except: &[(Instant, Instant)],
    ) -> Option<Instant> {
        self.sound(from, to, except).first().map(|b| b.0)
    }

    /// The end of the last sound in [`from`, `to`), outside `except`.
    pub fn last_sound(
        &self,
        from: Instant,
        to: Instant,
        except: &[(Instant, Instant)],
    ) -> Option<Instant> {
        self.sound(from, to, except).last().map(|b| b.1)
    }

    /// The longest stretch without sound in [`from`, `to`), outside
    /// `except` (cues count as silence): None if there was no sound at all.
    pub fn longest_silence(
        &self,
        from: Instant,
        to: Instant,
        except: &[(Instant, Instant)],
    ) -> Option<Duration> {
        let blocks = self.sound(from, to, except);
        let first = blocks.first()?;
        let mut longest = first.0.saturating_duration_since(from);
        for w in blocks.windows(2) {
            longest = longest.max(w[1].0.saturating_duration_since(w[0].1));
        }
        Some(longest)
    }

    /// Seconds of sound in [`from`, `to`).
    pub fn sound_secs(&self, from: Instant, to: Instant) -> f64 {
        self.sound(from, to, &[])
            .iter()
            .map(|(s, e)| (*e - *s).as_secs_f64())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech-like sound: a noisy, loud signal.
    fn voice(n: usize) -> Vec<i16> {
        let mut x = 12345u32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = f64::from((x >> 16) as i16) / 32768.0;
                ((0.3 * noise + 0.2 * (i as f64 * 0.07).sin()) * 32767.0) as i16
            })
            .collect()
    }

    /// A recording delivered in 20 ms frames from `start`, with a gap
    /// (nothing delivered) where `gap` says.
    fn timeline(start: Instant, pcm: &[i16], gap: Option<(usize, usize)>) -> Timeline {
        let mut t = Timeline::default();
        for (i, f) in pcm.chunks(320).enumerate() {
            let at = i * 320;
            if gap.is_some_and(|(a, b)| at >= a && at < b) {
                continue;
            }
            t.push(time_of(start, at), f.to_vec());
        }
        t
    }

    fn ms(a: Instant, b: Instant) -> f64 {
        if b >= a {
            (b - a).as_secs_f64() * 1000.0
        } else {
            -(a - b).as_secs_f64() * 1000.0
        }
    }

    #[test]
    fn a_cue_after_a_barge_in_is_found_and_set_aside() {
        let s = Instant::now();
        // 1 s of voice, 45 ms of nothing, the rising cue, 400 ms of nothing.
        let mut pcm = voice(16_000);
        pcm.extend(vec![0; 720]);
        pcm.extend(cue(true));
        pcm.extend(vec![0; 6400]);
        let t = timeline(s, &pcm, None);
        let (at, how) = t
            .find(
                &cue(true),
                s + Duration::from_millis(500),
                s + Duration::from_millis(1600),
            )
            .expect("found");
        assert!((ms(s, at) - 1045.0).abs() < 1.0, "{}", ms(s, at));
        assert!(how > 0.99, "{how}");
        // The other cue doesn't match.
        assert!(
            t.find(
                &cue(false),
                s + Duration::from_millis(500),
                s + Duration::from_millis(1600)
            )
            .is_none()
        );
        let except = [(at, at + cue_len())];
        let end = t
            .last_sound(s, s + Duration::from_millis(1600), &except)
            .unwrap();
        assert!((ms(s, end) - 1000.0).abs() <= 5.0, "{}", ms(s, end));
        // Without setting it aside the cue would look like voice.
        let end = t
            .last_sound(s, s + Duration::from_millis(1600), &[])
            .unwrap();
        assert!(ms(s, end) > 1100.0);
    }

    #[test]
    fn a_cue_mixed_with_voice_is_not_taken_for_a_cue() {
        let s = Instant::now();
        let mut pcm = voice(16_000);
        for (i, c) in cue(true).iter().enumerate() {
            pcm[8000 + i] = pcm[8000 + i].saturating_add(*c);
        }
        let t = timeline(s, &pcm, None);
        assert!(t.find(&cue(true), s, s + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn a_cue_is_found_through_jittery_time_stamps() {
        let s = Instant::now();
        let mut pcm = vec![0; 3200];
        pcm.extend(cue(true));
        pcm.extend(vec![0; 3200]);
        // 10 ms frames whose stamps wobble by up to ±1.5 ms, as Windows'.
        let mut t = Timeline::default();
        let mut x = 7u32;
        for (i, f) in pcm.chunks(160).enumerate() {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let wobble = f64::from((x >> 16) % 3001) / 1000.0 - 1.5;
            let at = time_of(s, i * 160) + Duration::from_micros((1500.0 + wobble * 1000.0) as u64);
            t.push_frame(at, f.to_vec(), false);
        }
        assert_eq!(
            t.stretches, 1,
            "jitter within the drift bound is one stretch"
        );
        let (at, how) = t
            .find(&cue(true), s, s + Duration::from_millis(500))
            .expect("found");
        // Placed from the first frame's stamp (1.5 ms late, ±1.5).
        assert!((ms(s, at) - 201.5).abs() <= 1.6, "{}", ms(s, at));
        assert!(how > 0.99, "{how}");
    }

    #[test]
    fn a_reported_gap_or_drift_starts_a_new_stretch() {
        let s = Instant::now();
        let mut t = Timeline::default();
        t.push_frame(s, vec![3000; 160], false);
        t.push_frame(time_of(s, 160), vec![3000; 160], false);
        // Windows says audio is missing: placed by its stamp.
        t.push_frame(s + Duration::from_millis(500), vec![3000; 160], true);
        // The stamps run 20 ms ahead of the count: placed by its stamp.
        t.push_frame(s + Duration::from_millis(530), vec![3000; 160], false);
        assert_eq!(t.stretches, 3);
        assert!(
            t.first_sound(
                s + Duration::from_millis(25),
                s + Duration::from_millis(495),
                &[]
            )
            .is_none()
        );
        let again = t
            .first_sound(
                s + Duration::from_millis(400),
                s + Duration::from_secs(1),
                &[],
            )
            .unwrap();
        assert!((ms(s, again) - 500.0).abs() < 1.0, "{}", ms(s, again));
    }

    #[test]
    fn gaps_are_silence_in_their_place() {
        let s = Instant::now();
        // Voice for 0.5 s, nothing delivered for 0.5 s, voice again.
        let mut pcm = voice(8000);
        pcm.extend(vec![0; 8000]);
        pcm.extend(voice(8000));
        let t = timeline(s, &pcm, Some((8000, 16000)));
        let end = t
            .last_sound(s, s + Duration::from_millis(900), &[])
            .unwrap();
        assert!((ms(s, end) - 500.0).abs() <= 5.0, "{}", ms(s, end));
        let again = t
            .first_sound(
                s + Duration::from_millis(510),
                s + Duration::from_secs(2),
                &[],
            )
            .unwrap();
        assert!((ms(s, again) - 1000.0).abs() <= 5.0, "{}", ms(s, again));
        let secs = t.sound_secs(s, s + Duration::from_millis(1500));
        assert!((secs - 1.0).abs() < 0.02, "{secs}");
        assert!(
            t.first_sound(
                s + Duration::from_millis(520),
                s + Duration::from_millis(990),
                &[]
            )
            .is_none()
        );
    }
}
