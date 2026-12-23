//! The spoken stop word, recognized offline by Windows' own speech engine
//! (SAPI's in-process recognizer), fed the microphone audio Buddy already
//! captures, so it hears exactly what Buddy hears and needs no second
//! microphone stream (a second stream on the same device can disturb the
//! first on some drivers).
//!
//! The stop phrases are one small grammar. Free dictation runs beside it as
//! a competitor: speech that is not a stop phrase ("don't stop the music")
//! is matched by dictation instead of being forced onto "stop". Each result
//! says which grammar won and how sure the engine was; the caller decides.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    E_NOTIMPL, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Media::Audio::{WAVE_FORMAT_PCM, WAVEFORMATEX};
use windows::Win32::Media::Speech::{
    ISpRecoContext, ISpRecoGrammar, ISpRecoResult, ISpRecognizer, ISpStream, SPEI_END_SR_STREAM,
    SPEI_FALSE_RECOGNITION, SPEI_RECOGNITION, SPEI_RESERVED1, SPEI_RESERVED2,
    SPET_LPARAM_IS_OBJECT, SPEVENT, SPLO_STATIC, SPRAF_Active, SPRAF_TopLevel, SPRS_ACTIVE,
    SPRST_ACTIVE, SPRST_INACTIVE_WITH_PURGE, SPSTATEHANDLE, SPWT_LEXICAL, SpInprocRecognizer,
    SpStream,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, ISequentialStream_Impl, IStream, IStream_Impl,
    LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_SET,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, implement, w};

use crate::com::Mta;

/// The audio Buddy feeds: 16 kHz 16-bit mono.
pub const RATE: u32 = 16_000;
const BYTES_PER_SECOND: u64 = RATE as u64 * 2;

/// SAPI's "WAVEFORMATEX follows" stream format (sapi.h; value read from the
/// Windows SDK's SAPI.Lib).
const SPDFID_WAVE_FORMAT_EX: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
/// SP_GETWHOLEPHRASE (SPPR_ALL_ELEMENTS, -1).
const WHOLE_PHRASE: u32 = u32::MAX;
const STOP_GRAMMAR: u64 = 1;
const DICTATION: u64 = 2;

#[derive(Debug, Clone)]
pub struct StopWordConfig {
    /// The phrases that mean stop, e.g. "stop", "buddy stop".
    pub phrases: Vec<String>,
    /// Milliseconds of silence after a phrase before the engine decides
    /// (SAPI's ResponseSpeed and ComplexResponseSpeed). Shorter answers
    /// sooner and cuts the phrase off sooner.
    pub response_ms: u32,
}

impl Default for StopWordConfig {
    fn default() -> Self {
        Self {
            phrases: vec!["stop".into(), "buddy stop".into(), "cancel".into()],
            response_ms: 150,
        }
    }
}

/// One thing the engine recognized (a stop phrase or not).
#[derive(Debug, Clone)]
pub struct Heard {
    /// The stop grammar won (not dictation, and not a rejected guess).
    pub stop: bool,
    /// The engine rejected it as too unsure (SAPI's false recognition).
    pub rejected: bool,
    pub text: String,
    /// SAPI's confidence class: -1 low, 0 normal, 1 high.
    pub confidence: i8,
    /// The engine's own score, engine-specific.
    pub engine_score: f32,
    /// When the phrase began and ended, on the microphone's clock.
    pub spoken: Option<(Instant, Instant)>,
    pub recognized_at: Instant,
}

#[derive(Debug, Clone)]
pub struct StopWordInfo {
    /// The speech engine in use.
    pub engine: String,
}

#[derive(Default)]
struct FeedState {
    bytes: VecDeque<u8>,
    /// Bytes handed to the engine so far (silence included): its stream
    /// position.
    read: u64,
    /// (stream offset, capture time) of each fed chunk, for timing.
    marks: VecDeque<(u64, Instant)>,
    /// Buddy has started feeding: from now on the engine hears the
    /// microphone.
    live: bool,
    /// The engine stopped reading and audio was dropped (said once).
    backlogged: bool,
    closed: bool,
}

/// The longest the engine waits for microphone audio before it is given
/// silence instead. A starved engine blocks every call into the recognizer
/// (measured: start-up took 10 s), and a live microphone never starves it.
const STARVED: Duration = Duration::from_millis(200);
/// The most audio kept waiting for the engine. It reads within 40 ms of the
/// audio arriving (measured); this much waiting means it has stopped, and
/// keeping more would only grow without end.
const BACKLOG: usize = 10 * BYTES_PER_SECOND as usize;

#[derive(Default)]
struct Feed {
    st: Mutex<FeedState>,
    more: Condvar,
}

impl Feed {
    /// Microphone audio, captured at `captured_at`, for the engine.
    fn push(&self, pcm: &[i16], captured_at: Instant) {
        let mut st = self.st.lock().unwrap();
        st.live = true;
        if st.bytes.len() > BACKLOG {
            // The engine is not reading. Drop what waits, and its timing:
            // audio fed from here on lands where it will be read.
            st.bytes.clear();
            let read = st.read;
            st.marks.retain(|(o, _)| *o < read);
            if !st.backlogged {
                st.backlogged = true;
                tracing::error!(
                    target: "buddy::stopword",
                    "the speech engine stopped taking audio; the spoken stop word is not working"
                );
            }
        }
        // Where this audio lands in the engine's stream: after what it has
        // read and what is queued.
        let at = st.read + st.bytes.len() as u64;
        st.marks.push_back((at, captured_at));
        // A minute of timing is plenty: results come within seconds.
        while st.marks.len() > 3000 {
            st.marks.pop_front();
        }
        st.bytes.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
        drop(st);
        self.more.notify_all();
    }

    /// Capture time of stream byte `offset`.
    fn time_of(&self, offset: u64) -> Option<Instant> {
        let st = self.st.lock().unwrap();
        let (at, t) = st.marks.iter().rev().find(|(o, _)| *o <= offset)?;
        let after = offset - at;
        Some(*t + Duration::from_nanos(after * 1_000_000_000 / BYTES_PER_SECOND))
    }
}

/// The engine's audio: blocks until Buddy has fed what it asks for, like a
/// live microphone. Ends (0 bytes) once closed.
#[implement(IStream)]
struct Source {
    feed: Arc<Feed>,
}

impl ISequentialStream_Impl for Source_Impl {
    fn Read(&self, pv: *mut core::ffi::c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        let want = cb as usize;
        let mut st = self.feed.st.lock().unwrap();
        // Before the first microphone audio the engine gets silence at the
        // pace of real time, not as fast as it can read: a burst of digital
        // silence set its idea of the room so low that the first second of
        // a noisy microphone read as speech (measured: the first "stop"
        // after start-up was missed in steady noise).
        let patience = if st.live {
            STARVED
        } else {
            Duration::from_nanos(want as u64 * 1_000_000_000 / BYTES_PER_SECOND)
        };
        {
            let until = Instant::now() + patience;
            while st.bytes.len() < want && !st.closed {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                st = self.feed.more.wait_timeout(st, left).unwrap().0;
            }
        }
        if st.closed && st.bytes.is_empty() {
            if !pcbread.is_null() {
                // SAFETY: the engine's out parameter.
                unsafe { *pcbread = 0 };
            }
            return S_FALSE;
        }
        let n = st.bytes.len().min(want);
        let (a, b) = st.bytes.as_slices();
        let first = a.len().min(n);
        // SAFETY: the engine gives a buffer of `cb` bytes; n <= cb. What the
        // microphone did not supply in time is silence.
        unsafe {
            let out = pv.cast::<u8>();
            std::ptr::copy_nonoverlapping(a.as_ptr(), out, first);
            std::ptr::copy_nonoverlapping(b.as_ptr(), out.add(first), n - first);
            std::ptr::write_bytes(out.add(n), 0, want - n);
        }
        st.bytes.drain(..n);
        st.read += want as u64;
        if !pcbread.is_null() {
            // SAFETY: the engine's out parameter.
            unsafe { *pcbread = cb };
        }
        S_OK
    }

    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Source_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, to: *mut u64) -> windows::core::Result<()> {
        // Only "where are we" (or a seek to where we are): live audio can't
        // go back or forward.
        let here = self.feed.st.lock().unwrap().read;
        let ok = (from == STREAM_SEEK_CUR && by == 0)
            || (from == STREAM_SEEK_SET && u64::try_from(by) == Ok(here));
        if !ok {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        if !to.is_null() {
            // SAFETY: the engine's out parameter.
            unsafe { *to = here };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CopyTo(
        &self,
        _: windows::core::Ref<IStream>,
        _: u64,
        _: *mut u64,
        _: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if out.is_null() {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        // SAFETY: the engine's out parameter; zeroed is a valid STATSTG.
        unsafe {
            *out = STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                // Live: no end in sight.
                cbSize: u64::MAX / 2,
                ..Default::default()
            };
        }
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

/// The stop-word listener. Feed it every microphone frame; it calls back on
/// its own thread with what it heard. Ends on drop.
pub struct StopWord {
    feed: Arc<Feed>,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    info: StopWordInfo,
}

impl std::fmt::Debug for StopWord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StopWord")
            .field("info", &self.info)
            .finish()
    }
}

impl StopWord {
    pub fn start(
        cfg: StopWordConfig,
        on_heard: impl Fn(Heard) + Send + 'static,
    ) -> Result<Self, String> {
        let feed = Arc::new(Feed::default());
        let quit = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (f, q) = (feed.clone(), quit.clone());
        let thread = std::thread::Builder::new()
            .name("buddy-stopword".into())
            .spawn(move || listen(&cfg, &f, &q, on_heard, &ready_tx))
            .map_err(|e| e.to_string())?;
        let mut me = Self {
            feed,
            quit,
            thread: Some(thread),
            info: StopWordInfo {
                engine: String::new(),
            },
        };
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(info)) => {
                me.info = info;
                Ok(me)
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the speech engine did not start within 10 s".into()),
        }
    }

    pub fn info(&self) -> &StopWordInfo {
        &self.info
    }

    /// Microphone audio (16 kHz mono), captured at `captured_at`.
    pub fn feed(&self, pcm: &[i16], captured_at: Instant) {
        self.feed.push(pcm, captured_at);
    }
}

impl Drop for StopWord {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
        self.feed.st.lock().unwrap().closed = true;
        self.feed.more.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn hr(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// The engine's thread: sets up, then turns its events into `Heard`.
fn listen(
    cfg: &StopWordConfig,
    feed: &Arc<Feed>,
    quit: &AtomicBool,
    on_heard: impl Fn(Heard),
    ready: &std::sync::mpsc::Sender<Result<StopWordInfo, String>>,
) {
    let _mta = match Mta::enter() {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(format!("COM: {e}")));
            return;
        }
    };
    // The grammars live as long as the listener: releasing one deletes it,
    // and with none left the engine ends the stream (measured).
    let (reco, ctx, _grammars, info) = match set_up(cfg, feed) {
        Ok(x) => x,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(info));
    while !quit.load(Ordering::SeqCst) {
        // SAFETY: waits on the context's own notification event.
        let _ = unsafe { ctx.WaitForNotifyEvent(100) };
        loop {
            let mut ev = SPEVENT::default();
            let mut got = 0u32;
            // SAFETY: one event into our buffer.
            if unsafe { ctx.GetEvents(1, &mut ev, &mut got) }.is_err() || got == 0 {
                break;
            }
            let id = ev._bitfield & 0xFFFF;
            let kind = (ev._bitfield >> 16) & 0xFFFF;
            // Only object events were asked for (results); take ownership so
            // the reference is released.
            let result = (kind == SPET_LPARAM_IS_OBJECT.0 && ev.lParam.0 != 0).then(|| {
                // SAFETY: SAPI hands one reference to the result with the event.
                unsafe { ISpRecoResult::from_raw(ev.lParam.0 as *mut _) }
            });
            if id == SPEI_END_SR_STREAM.0 && !quit.load(Ordering::SeqCst) {
                tracing::error!(
                    target: "buddy::stopword",
                    "the speech engine ended its audio; the spoken stop word is not working"
                );
            }
            let rejected = id == SPEI_FALSE_RECOGNITION.0;
            if (id == SPEI_RECOGNITION.0 || rejected)
                && let Some(r) = result
                && let Some(h) = heard(&r, rejected, feed)
            {
                on_heard(h);
            }
        }
    }
    // SAFETY: stops recognition before the objects are released.
    let _ = unsafe { reco.SetRecoState(SPRST_INACTIVE_WITH_PURGE) };
}

type Engine = (
    ISpRecognizer,
    ISpRecoContext,
    [ISpRecoGrammar; 2],
    StopWordInfo,
);

fn set_up(cfg: &StopWordConfig, feed: &Arc<Feed>) -> Result<Engine, String> {
    // SAFETY: COM calls on this thread's MTA; every pointer passed lives
    // for the call.
    unsafe {
        let reco: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)
            .map_err(hr("Windows' speech recognizer is not available"))?;
        let stream: ISpStream =
            CoCreateInstance(&SpStream, None, CLSCTX_ALL).map_err(hr("a speech stream"))?;
        let source: IStream = Source { feed: feed.clone() }.into();
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        stream
            .SetBaseStream(&source, &SPDFID_WAVE_FORMAT_EX, &format)
            .map_err(hr("the speech stream"))?;
        reco.SetInput(&stream, false)
            .map_err(hr("feeding the recognizer"))?;
        let ctx = reco.CreateRecoContext().map_err(hr(
            "a recognition context (is an English speech recognizer installed?)",
        ))?;
        ctx.SetNotifyWin32Event().map_err(hr("events"))?;
        let flag = |e: i32| 1u64 << e;
        let check = flag(SPEI_RESERVED1.0) | flag(SPEI_RESERVED2.0);
        let interest = flag(SPEI_RECOGNITION.0)
            | flag(SPEI_FALSE_RECOGNITION.0)
            | flag(SPEI_END_SR_STREAM.0)
            | check;
        ctx.SetInterest(interest, interest).map_err(hr("events"))?;

        let stop = ctx.CreateGrammar(STOP_GRAMMAR).map_err(hr("a grammar"))?;
        let mut state = SPSTATEHANDLE::default();
        stop.GetRule(
            w!("stop"),
            0,
            (SPRAF_TopLevel.0 | SPRAF_Active.0) as u32,
            true,
            &mut state,
        )
        .map_err(hr("the stop rule"))?;
        for p in &cfg.phrases {
            stop.AddWordTransition(
                state,
                SPSTATEHANDLE::default(),
                &HSTRING::from(p.as_str()),
                w!(" "),
                SPWT_LEXICAL,
                1.0,
                std::ptr::null(),
            )
            .map_err(hr("a stop phrase"))?;
        }
        stop.Commit(0).map_err(hr("the stop grammar"))?;
        stop.SetRuleState(PCWSTR::null(), std::ptr::null_mut(), SPRS_ACTIVE)
            .map_err(hr("the stop grammar"))?;
        let dictation = ctx.CreateGrammar(DICTATION).map_err(hr("a grammar"))?;
        dictation
            .LoadDictation(PCWSTR::null(), SPLO_STATIC)
            .map_err(hr("dictation"))?;
        // Without dictation beside it, half of the speech that merely
        // contains or resembles a stop phrase ("stop sign", "don't stop")
        // was taken for one (measured: 8 of 16).
        dictation
            .SetDictationState(SPRS_ACTIVE)
            .map_err(hr("dictation"))?;
        let ms = i32::try_from(cfg.response_ms).unwrap_or(i32::MAX);
        reco.SetPropertyNum(w!("ResponseSpeed"), ms)
            .map_err(hr("the response speed"))?;
        reco.SetPropertyNum(w!("ComplexResponseSpeed"), ms)
            .map_err(hr("the response speed"))?;
        let engine = reco
            .GetRecognizer()
            .ok()
            .and_then(|t| t.GetStringValue(PCWSTR::null()).ok())
            .map(|s| {
                let text = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as *const _));
                text
            })
            .unwrap_or_else(|| "?".into());
        reco.SetRecoState(SPRST_ACTIVE)
            .map_err(hr("starting recognition"))?;
        Ok((reco, ctx, [stop, dictation], StopWordInfo { engine }))
    }
}

/// A result as `Heard`.
fn heard(r: &ISpRecoResult, rejected: bool, feed: &Feed) -> Option<Heard> {
    let recognized_at = Instant::now();
    // SAFETY: the phrase and text are CoTaskMem allocations we free here.
    unsafe {
        let p = r.GetPhrase().ok()?;
        if p.is_null() {
            return None;
        }
        let phrase = &(*p).Base;
        let grammar = phrase.ullGrammarID;
        let confidence = phrase.Rule.Confidence;
        let engine_score = phrase.Rule.SREngineConfidence;
        let start = phrase.ullAudioStreamPosition;
        let end = start + u64::from(phrase.ulAudioSizeBytes);
        CoTaskMemFree(Some(p as *const _));
        let mut text = PWSTR::null();
        let _ = r.GetText(WHOLE_PHRASE, WHOLE_PHRASE, true, &mut text, None);
        let words = if text.is_null() {
            String::new()
        } else {
            let s = text.to_string().unwrap_or_default();
            CoTaskMemFree(Some(text.0 as *const _));
            s
        };
        let spoken = feed.time_of(start).zip(feed.time_of(end));
        Some(Heard {
            stop: grammar == STOP_GRAMMAR && !rejected,
            rejected,
            text: words,
            confidence,
            engine_score,
            spoken,
            recognized_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20 ms frames, one after another from `t`.
    fn frames(feed: &Feed, n: usize, t: Instant) {
        for i in 0..n {
            feed.push(&[1; 320], t + Duration::from_millis(20 * i as u64));
        }
    }

    #[test]
    fn audio_is_timed_by_where_it_lands_in_the_stream() {
        let feed = Feed::default();
        let t = Instant::now();
        frames(&feed, 10, t);
        // Byte 640 is the second frame's first sample; 960 is 10 ms into it.
        assert_eq!(feed.time_of(640), Some(t + Duration::from_millis(20)));
        assert_eq!(feed.time_of(960), Some(t + Duration::from_millis(30)));
    }

    #[test]
    fn an_engine_that_stops_reading_does_not_grow_the_queue_or_skew_timing() {
        let feed = Feed::default();
        let t = Instant::now();
        // The engine read the first second, then stopped.
        frames(&feed, 50, t);
        {
            let mut st = feed.st.lock().unwrap();
            st.bytes.drain(..32_000);
            st.read = 32_000;
        }
        let later = t + Duration::from_secs(1);
        frames(&feed, 30 * 50, later); // 30 s more
        let st = feed.st.lock().unwrap();
        assert!(st.backlogged);
        assert!(st.bytes.len() <= BACKLOG + 640, "{}", st.bytes.len());
        // What waits now starts right where the engine will read, and is
        // timed as the audio it is.
        let waiting = (st.bytes.len() / 640) as u64;
        drop(st);
        let first_waiting = later + Duration::from_millis(20 * (30 * 50 - waiting));
        assert_eq!(feed.time_of(32_000), Some(first_waiting));
        // What was read keeps its timing.
        assert_eq!(feed.time_of(640), Some(t + Duration::from_millis(20)));
    }
}
