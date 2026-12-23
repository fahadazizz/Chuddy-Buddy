//! Speaker playback with a queue that can be flushed at once.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{IAudioRenderClient, IMMDeviceEnumerator};

use super::device::{
    Device, Event, Flow, Mmcss, Watch, default_endpoint, describe, enumerator, wait_any,
};
use super::stream::{self, Opened, Options};
use super::{AudioError, Ctx, SPEAKER_RATE};
use crate::com::Mta;

#[derive(Debug, Clone)]
pub struct SpeakerConfig {
    pub rate: u32,
    /// Audio waits until this much is queued (or this long has passed) before
    /// playing starts, so a reply arriving in pieces doesn't stutter.
    pub prebuffer: Duration,
    /// The stream's buffer: the most that can still sound after a flush.
    pub buffer: Duration,
    pub communications: bool,
}

impl Default for SpeakerConfig {
    fn default() -> Self {
        Self {
            rate: SPEAKER_RATE,
            prebuffer: Duration::from_millis(60),
            buffer: Duration::from_millis(40),
            communications: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SpeakerInfo {
    pub device: Device,
    pub buffer: Duration,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeakerStats {
    /// Samples handed to Windows.
    pub played: u64,
    /// Times playing started from silence.
    pub starts: u64,
    /// Times the queue ran dry and audio for the same reply came within
    /// 300 ms: an audible hole.
    pub stutters: u64,
    pub flushes: u64,
    pub reopened: u64,
    pub failures: u64,
}

struct Queue {
    samples: VecDeque<i16>,
    first_queued: Option<Instant>,
    flush_requested: u64,
    flush_done: u64,
}

struct Shared {
    stop: AtomicBool,
    reopen: AtomicBool,
    changed: Arc<AtomicBool>,
    wake: Arc<Event>,
    queue: Mutex<Queue>,
    flushed: Condvar,
    /// Samples in Windows' buffer, not yet heard.
    in_device: AtomicU32,
    info: Mutex<SpeakerInfo>,
    stats: Mutex<SpeakerStats>,
}

/// A running playback stream. Dropping it stops playback.
pub struct Speaker {
    shared: Arc<Shared>,
    rate: u32,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Speaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Speaker")
            .field("info", &self.info())
            .finish()
    }
}

impl Speaker {
    pub fn start(cfg: SpeakerConfig) -> Result<Self, AudioError> {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            reopen: AtomicBool::new(false),
            changed: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Event::new()?),
            queue: Mutex::new(Queue {
                samples: VecDeque::new(),
                first_queued: None,
                flush_requested: 0,
                flush_done: 0,
            }),
            flushed: Condvar::new(),
            in_device: AtomicU32::new(0),
            info: Mutex::new(SpeakerInfo::default()),
            stats: Mutex::new(SpeakerStats::default()),
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let sh = shared.clone();
        let rate = cfg.rate;
        let thread = std::thread::Builder::new()
            .name("buddy-speaker".into())
            .spawn(move || run(cfg, &sh, ready_tx))
            .map_err(|e| AudioError::Thread(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                rate,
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

    /// Queues 16-bit mono samples at the stream's rate.
    pub fn play(&self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let mut q = self.shared.queue.lock().unwrap();
        if q.samples.is_empty() && q.first_queued.is_none() {
            q.first_queued = Some(Instant::now());
        }
        q.samples.extend(pcm);
        drop(q);
        self.shared.wake.set();
    }

    /// Queues little-endian 16-bit mono bytes, as Gemini sends them.
    pub fn play_bytes(&self, le: &[u8]) {
        let pcm: Vec<i16> = le
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        self.play(&pcm);
    }

    /// Drops everything queued and stops the device. When this returns, none
    /// of the old audio will be handed to Windows again; what Windows had
    /// already mixed (under one buffer) may still sound.
    pub fn flush(&self) {
        let mut q = self.shared.queue.lock().unwrap();
        q.samples.clear();
        q.first_queued = None;
        q.flush_requested += 1;
        let want = q.flush_requested;
        self.shared.wake.set();
        let _ = self
            .shared
            .flushed
            .wait_timeout_while(q, Duration::from_millis(500), |q| q.flush_done < want);
    }

    /// Audio not yet heard: queued plus in Windows' buffer.
    pub fn pending(&self) -> Duration {
        let queued = self.shared.queue.lock().unwrap().samples.len() as u64;
        let dev = u64::from(self.shared.in_device.load(Ordering::SeqCst));
        Duration::from_secs_f64((queued + dev) as f64 / f64::from(self.rate))
    }

    pub fn info(&self) -> SpeakerInfo {
        self.shared.info.lock().unwrap().clone()
    }

    pub fn stats(&self) -> SpeakerStats {
        *self.shared.stats.lock().unwrap()
    }

    /// Reopens on the current default device: what a device change does.
    pub fn reopen(&self) {
        self.shared.reopen.store(true, Ordering::SeqCst);
        self.shared.wake.set();
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Stream {
    // Fields drop in order: the render service before its client.
    render: IAudioRenderClient,
    opened: Opened,
}

fn open_stream(
    en: &IMMDeviceEnumerator,
    cfg: &SpeakerConfig,
    sh: &Shared,
) -> Result<Stream, AudioError> {
    let dev = default_endpoint(en, Flow::Speaker)?;
    let device = describe(&dev)?;
    let opened = stream::open(
        &dev,
        &Options {
            rate: cfg.rate,
            buffer: cfg.buffer,
            loopback: false,
            processing: if cfg.communications {
                stream::Processing::Communications
            } else {
                stream::Processing::Default
            },
        },
    )?;
    // SAFETY: the render service of an initialised render client.
    let render: IAudioRenderClient = unsafe { opened.client.GetService() }.ctx("render client")?;
    *sh.info.lock().unwrap() = SpeakerInfo {
        device,
        buffer: Duration::from_secs_f64(f64::from(opened.buffer_frames) / f64::from(cfg.rate)),
    };
    Ok(Stream { render, opened })
}

/// Moves as much queued audio as fits into Windows' buffer.
fn fill(s: &Stream, sh: &Shared) -> windows::core::Result<()> {
    // SAFETY: plain query on an initialised client.
    let padding = unsafe { s.opened.client.GetCurrentPadding() }?;
    let free = s.opened.buffer_frames.saturating_sub(padding);
    let mut q = sh.queue.lock().unwrap();
    let n = (free as usize).min(q.samples.len());
    if n > 0 {
        // SAFETY: GetBuffer returns room for `n` frames of the stream format
        // (16-bit mono), valid until ReleaseBuffer; we write exactly `n` samples.
        unsafe {
            let p = s.render.GetBuffer(n as u32)? as *mut i16;
            let out = std::slice::from_raw_parts_mut(p, n);
            for (o, v) in out.iter_mut().zip(q.samples.drain(..n)) {
                *o = v;
            }
            s.render.ReleaseBuffer(n as u32, 0)?;
        }
        sh.stats.lock().unwrap().played += n as u64;
    }
    if q.samples.is_empty() {
        q.first_queued = None;
    }
    sh.in_device.store(padding + n as u32, Ordering::SeqCst);
    Ok(())
}

fn run(cfg: SpeakerConfig, sh: &Shared, ready: SyncSender<Result<(), AudioError>>) {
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
        let watch = Watch::register(
            &en,
            Flow::Speaker.edataflow(),
            sh.changed.clone(),
            sh.wake.clone(),
        )?;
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
    tracing::info!(device = %sh.info.lock().unwrap().device.name, "audio playback started");

    let prebuffer = (cfg.prebuffer.as_secs_f64() * f64::from(cfg.rate)) as usize;
    let mut stream = Some(first);
    let mut playing = false;
    let mut drained_at: Option<Instant> = None;
    // The reopen error currently being retried: warned about once, not every second.
    let mut failing: Option<String> = None;
    loop {
        // Sleep until something happens; while waiting for the prebuffer, only until it's due.
        let mut timeout = Duration::from_millis(500);
        if !playing && let Some(t) = sh.queue.lock().unwrap().first_queued {
            timeout = cfg.prebuffer.saturating_sub(t.elapsed());
        }
        let mut handles = vec![sh.wake.handle()];
        if let Some(s) = &stream
            && playing
        {
            handles.push(s.opened.event.handle());
        }
        let _ = wait_any(&handles, timeout);
        if sh.stop.load(Ordering::SeqCst) {
            break;
        }

        let flush = {
            let q = sh.queue.lock().unwrap();
            (q.flush_done < q.flush_requested).then_some(q.flush_requested)
        };
        if let Some(want) = flush {
            if let Some(s) = &stream {
                // SAFETY: stopping and clearing an initialised client.
                unsafe {
                    let _ = s.opened.client.Stop();
                    let _ = s.opened.client.Reset();
                }
            }
            playing = false;
            drained_at = None;
            sh.in_device.store(0, Ordering::SeqCst);
            sh.stats.lock().unwrap().flushes += 1;
            sh.queue.lock().unwrap().flush_done = want;
            sh.flushed.notify_all();
            continue;
        }

        let switch =
            sh.changed.swap(false, Ordering::SeqCst) | sh.reopen.swap(false, Ordering::SeqCst);
        if switch || stream.is_none() {
            stream = None;
            playing = false;
            sh.in_device.store(0, Ordering::SeqCst);
            match open_stream(&en, &cfg, sh) {
                Ok(s) => {
                    stream = Some(s);
                    sh.stats.lock().unwrap().reopened += 1;
                    if failing.take().is_some() {
                        tracing::info!("audio playback works again");
                    }
                    tracing::info!(device = %sh.info.lock().unwrap().device.name, "audio playback reopened");
                }
                Err(e) => {
                    sh.stats.lock().unwrap().failures += 1;
                    let msg = e.to_string();
                    if failing.as_deref() != Some(msg.as_str()) {
                        tracing::warn!(
                            "could not open audio playback (retrying every second): {msg}"
                        );
                        failing = Some(msg);
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            continue;
        }
        let Some(s) = &stream else { continue };

        if !playing {
            let (len, since) = {
                let q = sh.queue.lock().unwrap();
                (q.samples.len(), q.first_queued.map(|t| t.elapsed()))
            };
            if len == 0 || (len < prebuffer && since.is_some_and(|d| d < cfg.prebuffer)) {
                continue;
            }
            // SAFETY: filling then starting an initialised, stopped client.
            let started = fill(s, sh).and_then(|()| unsafe { s.opened.client.Start() });
            match started {
                Ok(()) => {
                    playing = true;
                    let mut st = sh.stats.lock().unwrap();
                    st.starts += 1;
                    if drained_at.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
                        st.stutters += 1;
                    }
                }
                Err(e) => {
                    tracing::warn!("audio playback failed ({e}); reopening");
                    sh.reopen.store(true, Ordering::SeqCst);
                    sh.wake.set();
                }
            }
            continue;
        }

        if let Err(e) = fill(s, sh) {
            tracing::warn!("audio playback failed ({e}); reopening");
            sh.reopen.store(true, Ordering::SeqCst);
            sh.wake.set();
            continue;
        }
        let empty = sh.queue.lock().unwrap().samples.is_empty();
        if empty && sh.in_device.load(Ordering::SeqCst) == 0 {
            // Everything has been heard: stop, so the device clock idles.
            // SAFETY: stopping and clearing an initialised client.
            unsafe {
                let _ = s.opened.client.Stop();
                let _ = s.opened.client.Reset();
            }
            playing = false;
            drained_at = Some(Instant::now());
        }
    }
    tracing::info!("audio playback stopped");
}
