//! Windows' offline voice: speech without the network. Buddy uses it to say
//! when Gemini can't be reached, and the echo measurement uses it as real
//! speech (a steady tone would be removed by noise suppression and look like
//! cancelled echo).

use windows::Media::SpeechSynthesis::SpeechSynthesizer;
use windows::Storage::Streams::DataReader;
use windows::core::HSTRING;

use super::{AudioError, Ctx};
use crate::com::Mta;

/// Synthesised speech: 16-bit mono at `rate`.
#[derive(Debug, Clone)]
pub struct Speech {
    pub rate: u32,
    pub pcm: Vec<i16>,
    /// The Windows voice that spoke.
    pub voice: String,
}

/// Speaks `text` with Windows' default voice into memory.
pub fn synthesize(text: &str) -> Result<Speech, AudioError> {
    let _mta = Mta::enter().ctx("COM")?;
    let synth = SpeechSynthesizer::new().ctx("offline voice")?;
    let voice = synth
        .Voice()
        .and_then(|v| v.DisplayName())
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let stream = synth
        .SynthesizeTextToStreamAsync(&HSTRING::from(text))
        .and_then(|op| op.join())
        .ctx("speak")?;
    let size = stream.Size().ctx("speech size")?;
    let size = u32::try_from(size).map_err(|_| AudioError::BadSpeech("too long".into()))?;
    let reader = stream
        .GetInputStreamAt(0)
        .and_then(|s| DataReader::CreateDataReader(&s))
        .ctx("read speech")?;
    reader
        .LoadAsync(size)
        .and_then(|op| op.join())
        .ctx("read speech")?;
    let mut wav = vec![0u8; size as usize];
    reader.ReadBytes(&mut wav).ctx("read speech")?;
    let (rate, pcm) = parse_wav(&wav)?;
    Ok(Speech { rate, pcm, voice })
}

/// 16-bit PCM WAV (mono or stereo, which is mixed down) to (rate, samples).
fn parse_wav(b: &[u8]) -> Result<(u32, Vec<i16>), AudioError> {
    let bad = |m: &str| AudioError::BadSpeech(m.into());
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(bad("not a WAV file"));
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut i = 12;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    while i + 8 <= b.len() {
        let (id, len) = (&b[i..i + 4], u32_at(i + 4) as usize);
        let body = i + 8;
        let end = body.saturating_add(len).min(b.len());
        if id == b"fmt " && len >= 16 && body + 16 <= b.len() {
            fmt = Some((
                u16_at(body),
                u16_at(body + 2),
                u32_at(body + 4),
                u16_at(body + 14),
            ));
        } else if id == b"data" {
            let (tag, channels, rate, bits) = fmt.ok_or_else(|| bad("data before format"))?;
            // 1 = PCM; 0xFFFE = extensible, which Windows uses for PCM too.
            if !(tag == 1 || tag == 0xFFFE) || bits != 16 || !(1..=2).contains(&channels) {
                return Err(bad(&format!(
                    "format {tag:#x}, {channels} channels, {bits} bits"
                )));
            }
            let samples = b[body..end]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c));
            let pcm = if channels == 1 {
                samples.collect()
            } else {
                let s: Vec<i16> = samples.collect();
                s.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| ((i32::from(p[0]) + i32::from(p[1])) / 2) as i16)
                    .collect()
            };
            return Ok((rate, pcm));
        }
        i = body + len + (len & 1);
    }
    Err(bad("no audio data"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(channels: u16, rate: u32, data: &[i16]) -> Vec<u8> {
        let mut d: Vec<u8> = data.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut w = b"RIFF\0\0\0\0WAVE".to_vec();
        w.extend(b"LIST\x03\0\0\0abc\0"); // an odd-sized chunk to skip, padded
        w.extend(b"fmt \x10\0\0\0");
        w.extend(1u16.to_le_bytes());
        w.extend(channels.to_le_bytes());
        w.extend(rate.to_le_bytes());
        w.extend((rate * 2 * u32::from(channels)).to_le_bytes());
        w.extend((2 * channels).to_le_bytes());
        w.extend(16u16.to_le_bytes());
        w.extend(b"data");
        w.extend((d.len() as u32).to_le_bytes());
        w.append(&mut d);
        w
    }

    #[test]
    fn wav_files_are_read() {
        assert_eq!(
            parse_wav(&wav(1, 22_050, &[1, -2, 3])).unwrap(),
            (22_050, vec![1, -2, 3])
        );
        assert_eq!(
            parse_wav(&wav(2, 16_000, &[10, 20, -4, -6])).unwrap(),
            (16_000, vec![15, -5])
        );
        assert!(parse_wav(b"RIFF\0\0\0\0AVI ").is_err());
        assert!(parse_wav(&wav(1, 8000, &[])[..36]).is_err());
    }
}
