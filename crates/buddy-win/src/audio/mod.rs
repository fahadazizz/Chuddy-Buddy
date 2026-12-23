//! Microphone and speaker through WASAPI shared mode.
//!
//! Windows converts to and from the formats Gemini Live uses (16 kHz mono
//! 16-bit in, 24 kHz mono 16-bit out) with `AUTOCONVERTPCM`, so Buddy has no
//! resampler of its own. Each stream runs on its own thread, registered with
//! MMCSS ("Pro Audio") so a busy PC doesn't starve it, and follows the
//! default *communications* device: when the person plugs in a headset or
//! Windows switches device, the stream reopens on the new one.
//!
//! Buddy opts its streams out of Windows' ducking, so other apps don't get
//! quieter just because Buddy is listening.

mod device;
mod mic;
pub mod signal;
mod speaker;
mod stream;
mod tts;

pub use device::{Device, Flow, default_device, speaker_volume};
pub use mic::{Mic, MicConfig, MicFrame, MicInfo, MicStats, Source};
pub use speaker::{Speaker, SpeakerConfig, SpeakerInfo, SpeakerStats};
pub use stream::{EchoControl, Processing};
pub use tts::{Speech, synthesize};

/// Microphone rate Gemini Live takes.
pub const MIC_RATE: u32 = 16_000;
/// Rate Gemini Live speaks at.
pub const SPEAKER_RATE: u32 = 24_000;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no {0} is connected or enabled in Windows")]
    NoDevice(&'static str),
    #[error(
        "Windows blocks the microphone: turn on Settings > Privacy & security > Microphone > \"Microphone access\" and \"Let desktop apps access your microphone\""
    )]
    Blocked,
    #[error("{what}: {source}")]
    Win {
        what: &'static str,
        source: windows::core::Error,
    },
    #[error("the audio thread stopped: {0}")]
    Thread(String),
    #[error("the offline voice returned audio Buddy can't read: {0}")]
    BadSpeech(String),
}

pub(crate) trait Ctx<T> {
    fn ctx(self, what: &'static str) -> Result<T, AudioError>;
}

impl<T> Ctx<T> for windows::core::Result<T> {
    fn ctx(self, what: &'static str) -> Result<T, AudioError> {
        self.map_err(|source| {
            // E_ACCESSDENIED: the privacy switch for desktop apps is off.
            if source.code().0 as u32 == 0x8007_0005 {
                AudioError::Blocked
            } else {
                AudioError::Win { what, source }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_denied_is_reported_as_the_privacy_switch() {
        let denied =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005_u32 as i32));
        assert!(matches!(
            Err::<(), _>(denied).ctx("x"),
            Err(AudioError::Blocked)
        ));
        assert!(
            AudioError::Blocked
                .to_string()
                .contains("Microphone access")
        );
        let other =
            windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005_u32 as i32));
        assert!(matches!(
            Err::<(), _>(other).ctx("x"),
            Err(AudioError::Win { .. })
        ));
    }
}
