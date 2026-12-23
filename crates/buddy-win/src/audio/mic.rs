//! Microphone capture (or, for measuring, a loopback of what the speaker plays).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, IAudioCaptureClient,
    IMMDeviceEnumerator,
};

use super::device::{
    Device, Event, Flow, Mmcss, Watch, default_endpoint, describe, enumerator, instant_of_qpc,
    wait_any,
};
use super::signal::is_digital_silence;
use super::stream::{self, EchoControl, Opened, Options, Processing};
use super::{AudioError, Ctx, MIC_RATE};
use crate::com::Mta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The default communications microphone.
    Mic,
    /// What the default communications speaker is playing (all apps mixed).
    /// For measurements: playback timing, flushes, echo reference.
    Loopback,
}

#[derive(Debug, Clone)]
pub struct MicConfig {
    pub rate: u32,
    /// Audio is delivered in frames of this length.
    pub frame: Duration,
    pub source: Source,
    /// What Windows does to the sound (only for `Source::Mic`).
    pub processing: Processing,
}

impl Default for MicConfig {
    fn default() -> Self {
        Self {
            rate: MIC_RATE,
            frame: Duration::from_millis(20),
            source: Source::Mic,
            // Measured: lost no speech, where the default and communications
            // modes gated quiet sound and the start of words.
            processing: Processing::Speech,
        }
    }
}

/// One frame of 16-bit mono audio.
#[derive(Debug, Clone)]
pub struct MicFrame {
    pub pcm: Vec<i16>,
    /// When its first sample was captured (the device clock, not delivery time).
    pub captured_at: Instant,
    /// Audio is missing just before this frame (a glitch, device switch or,
    /// for loopback, nothing played).
    pub after_gap: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MicInfo {
    pub device: Device,
    pub echo: EchoControl,
    /// The stream's buffer.
    pub buffer: Duration,
    /// Whether the device can give its unprocessed signal (`None`: unknown).
    pub raw_supported: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MicStats {
    pub frames: u64,
    /// Frames of digital silence (every sample within ±2 of zero, far below
    /// any real room): a muted or blocked microphone, or the driver's mute
    /// while a stream starts (about 0.7 s on the Conexant headset input).
    pub zero_frames: u64,
    /// Places where captured audio was lost (microphone only).
    pub gaps: u64,
    /// Times the stream reopened (device change, error, or a stalled device).
    pub reopened: u64,
    /// Failed attempts to reopen.
    pub failures: u64,
    /// Right now Windows refuses the microphone (privacy settings); Buddy
    /// keeps retrying and resumes by itself once it is allowed again.
    pub blocked: bool,
}

struct Shared {
    stop: AtomicBool,
    reopen: AtomicBool,
    changed: Arc<AtomicBool>,
    wake: Arc<Event>,
    info: Mutex<MicInfo>,
    stats: Mutex<MicStats>,
}

/// A running capture stream. Dropping it stops the stream.
pub struct Mic {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Mic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mic").field("info", &self.info()).finish()
    }
}

impl Mic {
    /// Opens the stream and calls `on_frame` on the audio thread for every
    /// frame. `on_frame` must return quickly (hand the frame on) and not panic.
    pub fn start(
        cfg: MicConfig,
        on_frame: impl FnMut(MicFrame) + Send + 'static,
    ) -> Result<Self, AudioError> {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            reopen: AtomicBool::new(false),
            changed: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Event::new()?),
            info: Mutex::new(MicInfo::default()),
            stats: Mutex::new(MicStats::default()),
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let sh = shared.clone();
        let name = match cfg.source {
            Source::Mic => "buddy-mic",
            Source::Loopback => "buddy-loopback",
        };
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(cfg, &sh, on_frame, ready_tx))
            .map_err(|e| AudioError::Thread(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(AudioError::Thread("ended while opening".into()))
            }
        }
    }

    pub fn info(&self) -> MicInfo {
        self.shared.info.lock().unwrap().clone()
    }

    pub fn stats(&self) -> MicStats {
        *self.shared.stats.lock().unwrap()
    }

    /// Reopens on the current default device: what a device change does.
    pub fn reopen(&self) {
        self.shared.reopen.store(true, Ordering::SeqCst);
        self.shared.wake.set();
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Stream {
    // Fields drop in order: the capture service before its client.
    capture: IAudioCaptureClient,
    opened: Opened,
    first_packet: bool,
}

fn open_stream(
    en: &IMMDeviceEnumerator,
    cfg: &MicConfig,
    sh: &Shared,
) -> Result<Stream, AudioError> {
    let flow = match cfg.source {
        Source::Mic => Flow::Mic,
        Source::Loopback => Flow::Speaker,
    };
    let dev = default_endpoint(en, flow)?;
    let device = describe(&dev)?;
    let opened = stream::open(
        &dev,
        &Options {
            rate: cfg.rate,
            buffer: Duration::from_millis(100),
            loopback: cfg.source == Source::Loopback,
            processing: if cfg.source == Source::Mic {
                cfg.processing
            } else {
                Processing::Default
            },
        },
    )?;
    // SAFETY: the capture service of an initialised capture/loopback client.
    let capture: IAudioCaptureClient =
        unsafe { opened.client.GetService() }.ctx("capture client")?;
    let echo = if cfg.source == Source::Mic && cfg.processing == Processing::Communications {
        let speaker = default_endpoint(en, Flow::Speaker)
            .and_then(|d| describe(&d))
            .ok();
        stream::echo_control(&opened.client, speaker.as_ref().map(|d| d.id.as_str()))
    } else {
        EchoControl::default()
    };
    // SAFETY: starts an initialised client.
    unsafe { opened.client.Start() }.ctx("start the microphone")?;
    *sh.info.lock().unwrap() = MicInfo {
        device,
        echo,
        buffer: Duration::from_secs_f64(f64::from(opened.buffer_frames) / f64::from(cfg.rate)),
        raw_supported: super::device::raw_supported(&dev),
    };
    Ok(Stream {
        capture,
        opened,
        first_packet: true,
    })
}

/// Turns packets of any size into fixed frames, timed by the device clock.
struct Framer {
    rate: u32,
    len: usize,
    pending: Vec<i16>,
    /// When `pending[0]` was captured.
    at: Option<Instant>,
    gap: bool,
}

impl Framer {
    fn dur(&self, samples: usize) -> Duration {
        Duration::from_secs_f64(samples as f64 / f64::from(self.rate))
    }

    /// Adds a packet captured at `at`; returns whether audio was lost before it.
    fn push(&mut self, samples: &[i16], at: Instant, discontinuity: bool) -> bool {
        let mut lost = discontinuity;
        if let Some(p0) = self.at {
            let expected = p0 + self.dur(self.pending.len());
            // A packet is 10 ms; device-clock jitter is far below 8 ms.
            if at > expected + Duration::from_millis(8) {
                lost = true;
            }
        }
        if lost {
            self.pending.clear();
            self.gap = true;
        }
        // Re-anchor on every packet so frame times never drift.
        self.at = Some(at.checked_sub(self.dur(self.pending.len())).unwrap_or(at));
        self.pending.extend_from_slice(samples);
        lost
    }

    fn next(&mut self) -> Option<MicFrame> {
        if self.pending.len() < self.len {
            return None;
        }
        let pcm: Vec<i16> = self.pending.drain(..self.len).collect();
        let captured_at = self.at?;
        self.at = Some(captured_at + self.dur(self.len));
        let after_gap = std::mem::take(&mut self.gap);
        Some(MicFrame {
            pcm,
            captured_at,
            after_gap,
        })
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.at = None;
        self.gap = true;
    }
}

fn run(
    cfg: MicConfig,
    sh: &Shared,
    mut on_frame: impl FnMut(MicFrame),
    ready: SyncSender<Result<(), AudioError>>,
) {
    // Declared first, dropped last: every COM object below is gone by then.
    let _mta = match Mta::enter().ctx("COM") {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _mmcss = Mmcss::enter();
    let setup = (|| {
        let en = enumerator()?;
        let flow = match cfg.source {
            Source::Mic => Flow::Mic,
            Source::Loopback => Flow::Speaker,
        };
        let watch = Watch::register(&en, flow.edataflow(), sh.changed.clone(), sh.wake.clone())?;
        let s = open_stream(&en, &cfg, sh)?;
        Ok::<_, AudioError>((en, watch, s))
    })();
    let (en, _watch, first) = match setup {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    tracing::info!(device = %sh.info.lock().unwrap().device.name, source = ?cfg.source, "audio capture started");

    let len = (u64::from(cfg.rate) * cfg.frame.as_millis() as u64 / 1000) as usize;
    let mut framer = Framer {
        rate: cfg.rate,
        len,
        pending: Vec::with_capacity(len * 4),
        at: None,
        gap: false,
    };
    let mut stream = Some(first);
    let mut last_data = Instant::now();
    // The reopen error currently being retried: warned about once, not every second.
    let mut failing: Option<String> = None;
    let mut zeros = vec![0i16; 0];
    loop {
        let mut handles: Vec<HANDLE> = vec![sh.wake.handle()];
        if let Some(s) = &stream {
            handles.push(s.opened.event.handle());
        }
        let timeout = if stream.is_some() { 500 } else { 1000 };
        let _ = wait_any(&handles, Duration::from_millis(timeout));
        if sh.stop.load(Ordering::SeqCst) {
            break;
        }
        // A microphone delivers every 10 ms; silence for 2 s means a stuck device.
        let stalled = cfg.source == Source::Mic
            && stream.is_some()
            && last_data.elapsed() > Duration::from_secs(2);
        if stalled {
            tracing::warn!("the microphone stopped delivering audio; reopening");
        }
        let switch =
            sh.changed.swap(false, Ordering::SeqCst) | sh.reopen.swap(false, Ordering::SeqCst);
        if switch || stalled || stream.is_none() {
            stream = None;
            framer.reset();
            match open_stream(&en, &cfg, sh) {
                Ok(s) => {
                    stream = Some(s);
                    last_data = Instant::now();
                    let mut st = sh.stats.lock().unwrap();
                    st.reopened += 1;
                    st.blocked = false;
                    drop(st);
                    if failing.take().is_some() {
                        tracing::info!("audio capture works again");
                    }
                    tracing::info!(device = %sh.info.lock().unwrap().device.name, "audio capture reopened");
                }
                Err(e) => {
                    let mut st = sh.stats.lock().unwrap();
                    st.failures += 1;
                    st.blocked = matches!(e, AudioError::Blocked);
                    drop(st);
                    let msg = e.to_string();
                    if failing.as_deref() != Some(msg.as_str()) {
                        tracing::warn!(
                            "could not open audio capture (retrying every second): {msg}"
                        );
                        failing = Some(msg);
                    }
                }
            }
            continue;
        }
        let Some(s) = stream.as_mut() else { continue };
        match drain(s, &mut framer, &mut zeros, cfg.source, sh, &mut on_frame) {
            Ok(true) => last_data = Instant::now(),
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("audio capture failed ({e}); reopening");
                sh.reopen.store(true, Ordering::SeqCst);
                sh.wake.set();
            }
        }
    }
    tracing::info!("audio capture stopped");
}

/// Reads every waiting packet; returns whether any arrived.
fn drain(
    s: &mut Stream,
    framer: &mut Framer,
    zeros: &mut Vec<i16>,
    source: Source,
    sh: &Shared,
    on_frame: &mut impl FnMut(MicFrame),
) -> windows::core::Result<bool> {
    let mut got = false;
    loop {
        // SAFETY: plain query on a started capture client.
        if unsafe { s.capture.GetNextPacketSize() }? == 0 {
            return Ok(got);
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
        // SAFETY: out-pointers to locals; the buffer stays valid until ReleaseBuffer.
        unsafe {
            s.capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
        }?;
        got = true;
        let at = instant_of_qpc(qpc);
        let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
        // The first packet after Start is often flagged; it is not a loss.
        let discontinuity =
            flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0 && !s.first_packet;
        s.first_packet = false;
        let n = frames as usize;
        let samples: &[i16] = if silent || data.is_null() {
            zeros.resize(n, 0);
            &zeros[..n]
        } else {
            // SAFETY: the stream format is 16-bit mono, so the buffer holds `n`
            // i16 samples, 2-byte aligned (WASAPI buffers are aligned).
            unsafe { std::slice::from_raw_parts(data as *const i16, n) }
        };
        let lost = framer.push(samples, at, discontinuity);
        // SAFETY: releases exactly the packet obtained above.
        unsafe { s.capture.ReleaseBuffer(frames) }?;
        let mut st = sh.stats.lock().unwrap();
        if lost && source == Source::Mic {
            st.gaps += 1;
        }
        while let Some(f) = framer.next() {
            st.frames += 1;
            if is_digital_silence(&f.pcm) {
                st.zero_frames += 1;
            }
            drop(st);
            on_frame(f);
            st = sh.stats.lock().unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framer() -> Framer {
        Framer {
            rate: 16_000,
            len: 320,
            pending: Vec::new(),
            at: None,
            gap: false,
        }
    }

    #[test]
    fn packets_become_frames_timed_by_the_device_clock() {
        let mut f = framer();
        let t0 = Instant::now();
        // 10 ms packets of 160 samples, each stamped by the device.
        for i in 0..5u64 {
            let lost = f.push(&[i as i16; 160], t0 + Duration::from_millis(10 * i), false);
            assert!(!lost);
        }
        let a = f.next().unwrap();
        let b = f.next().unwrap();
        assert!(f.next().is_none(), "half a frame stays pending");
        assert_eq!(a.pcm.len(), 320);
        assert_eq!(a.captured_at, t0);
        assert_eq!(b.captured_at, t0 + Duration::from_millis(20));
        assert!(!a.after_gap && !b.after_gap);
    }

    #[test]
    fn a_late_packet_is_a_gap_and_partial_audio_is_dropped() {
        let mut f = framer();
        let t0 = Instant::now();
        f.push(&[1; 160], t0, false);
        // The next packet should be stamped t0+10 ms; it comes 40 ms late.
        assert!(f.push(&[2; 160], t0 + Duration::from_millis(50), false));
        f.push(&[3; 160], t0 + Duration::from_millis(60), false);
        let fr = f.next().unwrap();
        assert!(fr.after_gap);
        assert_eq!(fr.captured_at, t0 + Duration::from_millis(50));
        assert_eq!(
            (fr.pcm[0], fr.pcm[319]),
            (2, 3),
            "no stale samples before the gap"
        );
    }

    #[test]
    fn small_jitter_is_not_a_gap() {
        let mut f = framer();
        let t0 = Instant::now();
        f.push(&[0; 160], t0, false);
        assert!(!f.push(&[0; 160], t0 + Duration::from_millis(13), false));
        assert!(
            f.push(&[0; 160], t0 + Duration::from_millis(23), true),
            "flagged by Windows"
        );
    }
}
