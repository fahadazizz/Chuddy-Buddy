//! Opening one shared-mode WASAPI stream: the part mic and speaker share.

use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW,
    AUDIO_EFFECT, AUDIO_EFFECT_STATE_ON, AudioCategory_Communications, AudioCategory_Other,
    AudioCategory_Speech, AudioClientProperties, IAcousticEchoCancellationControl, IAudioClient2,
    IAudioEffectsManager, IAudioSessionControl, IAudioSessionControl2, IMMDevice, WAVE_FORMAT_PCM,
    WAVEFORMATEX,
};
use windows::Win32::Media::KernelStreaming::AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::core::{HSTRING, Interface};

use super::device::Event;
use super::{AudioError, Ctx};

pub(crate) struct Opened {
    pub client: IAudioClient2,
    pub event: Event,
    /// Frames the stream's buffer holds.
    pub buffer_frames: u32,
}

pub(crate) struct Options {
    pub rate: u32,
    pub buffer: Duration,
    pub loopback: bool,
    pub processing: Processing,
}

/// What Windows does to a stream's sound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Processing {
    /// The device's default effects.
    #[default]
    Default,
    /// Windows' voice-call processing: echo cancellation where offered,
    /// noise suppression, automatic gain.
    Communications,
    /// The processing Windows applies for speech recognition.
    Speech,
    /// The device's raw signal, with its effects bypassed, where the device
    /// supports it (otherwise the default effects).
    Unprocessed,
}

/// 16-bit mono PCM at `rate`; Windows converts from and to the device's mix format.
fn format(rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

pub(crate) fn open(dev: &IMMDevice, o: &Options) -> Result<Opened, AudioError> {
    // SAFETY: activates an audio client on a live device.
    let client: IAudioClient2 = unsafe { dev.Activate(CLSCTX_ALL, None) }.ctx("audio client")?;
    let (category, options) = match o.processing {
        Processing::Default => (None, AUDCLNT_STREAMOPTIONS_NONE),
        Processing::Communications => (
            Some(AudioCategory_Communications),
            AUDCLNT_STREAMOPTIONS_NONE,
        ),
        Processing::Speech => (Some(AudioCategory_Speech), AUDCLNT_STREAMOPTIONS_NONE),
        Processing::Unprocessed => (Some(AudioCategory_Other), AUDCLNT_STREAMOPTIONS_RAW),
    };
    if let Some(category) = category {
        let props = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: category,
            Options: options,
        };
        // SAFETY: `props` is a fully initialised struct that outlives the call;
        // it must be set before Initialize.
        unsafe { client.SetClientProperties(&props) }.ctx("stream category")?;
    }
    let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if o.loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    let fmt = format(o.rate);
    let hns = (o.buffer.as_nanos() / 100) as i64;
    // SAFETY: `fmt` outlives the call; shared mode with periodicity 0 as
    // documented for event-driven shared streams.
    unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, hns, 0, &fmt, None) }
        .ctx("open the stream")?;
    let event = Event::new()?;
    // SAFETY: the event lives as long as the stream (both are in `Opened`,
    // and the client is released first, as fields drop in order).
    unsafe { client.SetEventHandle(event.handle()) }.ctx("stream event")?;
    // SAFETY: plain query on an initialised client.
    let buffer_frames = unsafe { client.GetBufferSize() }.ctx("buffer size")?;
    // Don't make other apps quieter while Buddy listens or speaks.
    // SAFETY: session interfaces of an initialised client.
    let _ = unsafe {
        client
            .GetService::<IAudioSessionControl>()
            .and_then(|s| s.cast::<IAudioSessionControl2>())
            .and_then(|s| s.SetDuckingPreference(true))
    };
    Ok(Opened {
        client,
        event,
        buffer_frames,
    })
}

/// What Windows offers for echo on a capture stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EchoControl {
    /// The mic's processing includes echo cancellation.
    pub offered: bool,
    /// ...and it is on.
    pub on: bool,
    /// Buddy pointed it at the speaker it plays on (Windows 11 API).
    pub reference: Option<String>,
}

/// Reads the capture stream's effects and, where offered, points echo
/// cancellation at `speaker_id`.
pub(crate) fn echo_control(client: &IAudioClient2, speaker_id: Option<&str>) -> EchoControl {
    let mut out = EchoControl::default();
    // SAFETY: GetAudioEffects returns a CoTaskMem array of `n` effects that we
    // read and free once.
    unsafe {
        if let Ok(fx) = client.GetService::<IAudioEffectsManager>() {
            let mut p: *mut AUDIO_EFFECT = std::ptr::null_mut();
            let mut n = 0u32;
            if fx.GetAudioEffects(&mut p, &mut n).is_ok() && !p.is_null() {
                for e in std::slice::from_raw_parts(p, n as usize) {
                    if e.id == AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION {
                        out.offered = true;
                        out.on = e.state == AUDIO_EFFECT_STATE_ON;
                    }
                }
                CoTaskMemFree(Some(p as _));
            }
        }
        if let (Some(id), Ok(aec)) = (
            speaker_id,
            client.GetService::<IAcousticEchoCancellationControl>(),
        ) && aec
            .SetEchoCancellationRenderEndpoint(&HSTRING::from(id))
            .is_ok()
        {
            out.reference = Some(id.to_owned());
        }
    }
    out
}
