//! Audio endpoints, the plumbing every stream shares (events, MMCSS, device
//! clock), and the watch on Windows' default device.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, WAIT_EVENT, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eCommunications, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::{PCWSTR, implement, w};

use super::{AudioError, Ctx};
use crate::com::Mta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Mic,
    Speaker,
}

impl Flow {
    pub(crate) fn edataflow(self) -> EDataFlow {
        match self {
            Self::Mic => eCapture,
            Self::Speaker => eRender,
        }
    }

    pub(crate) fn noun(self) -> &'static str {
        match self {
            Self::Mic => "microphone",
            Self::Speaker => "speaker or headphones",
        }
    }
}

/// An audio endpoint as Windows names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Device {
    /// Windows' endpoint ID (stable for the device).
    pub id: String,
    /// What Sound settings shows, e.g. "Microphone Array (Realtek Audio)".
    pub name: String,
}

/// Buddy uses the default *communications* device: the one Windows (and the
/// person, in Sound settings) picks for calls.
pub(crate) const ROLE: ERole = eCommunications;

pub(crate) fn enumerator() -> Result<IMMDeviceEnumerator, AudioError> {
    // SAFETY: creating the system device enumerator; the calling thread is in
    // the MTA (every caller holds an `Mta`).
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ctx("device enumerator")
}

pub(crate) fn default_endpoint(
    en: &IMMDeviceEnumerator,
    flow: Flow,
) -> Result<IMMDevice, AudioError> {
    // SAFETY: plain query on a live enumerator.
    unsafe { en.GetDefaultAudioEndpoint(flow.edataflow(), ROLE) }.map_err(|e| {
        // E_NOTFOUND: no endpoint of this kind is active.
        if e.code().0 as u32 == 0x8007_0490 {
            AudioError::NoDevice(flow.noun())
        } else {
            AudioError::Win {
                what: "default device",
                source: e,
            }
        }
    })
}

pub(crate) fn describe(dev: &IMMDevice) -> Result<Device, AudioError> {
    // SAFETY: GetId returns a CoTaskMem string that we copy and free once.
    let id = unsafe {
        let p = dev.GetId().ctx("device id")?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    };
    // SAFETY: read-only property store of a live device; the PROPVARIANT owns
    // its value and frees it on drop.
    let name = unsafe {
        dev.OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .map(|v| v.to_string())
            .unwrap_or_default()
    };
    Ok(Device { id, name })
}

/// Whether the device can give its raw, unprocessed signal (`None`: it doesn't say).
pub(crate) fn raw_supported(dev: &IMMDevice) -> Option<bool> {
    // System.Devices.AudioDevice.RawProcessingSupported (propkey.h).
    const RAW: PROPERTYKEY = PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb),
        pid: 2,
    };
    // SAFETY: read-only property store of a live device; the PROPVARIANT owns
    // its value and frees it on drop.
    unsafe {
        let v = dev.OpenPropertyStore(STGM_READ).ok()?.GetValue(&RAW).ok()?;
        if v.is_empty() {
            None
        } else {
            bool::try_from(&v).ok()
        }
    }
}

/// The default communications device for `flow`, or why there is none.
pub fn default_device(flow: Flow) -> Result<Device, AudioError> {
    let _mta = Mta::enter().ctx("COM")?;
    describe(&default_endpoint(&enumerator()?, flow)?)
}

/// The default speaker's volume (0..1) and whether it is muted. Read only.
pub fn speaker_volume() -> Result<(f32, bool), AudioError> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    let _mta = Mta::enter().ctx("COM")?;
    let dev = default_endpoint(&enumerator()?, Flow::Speaker)?;
    // SAFETY: activates the volume interface of a live device and reads it.
    unsafe {
        let v: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).ctx("speaker volume")?;
        let level = v.GetMasterVolumeLevelScalar().ctx("speaker volume")?;
        let muted = v.GetMute().ctx("speaker mute")?.as_bool();
        Ok((level, muted))
    }
}

/// A Win32 auto-reset event, usable from any thread.
#[derive(Debug)]
pub(crate) struct Event(HANDLE);

// SAFETY: an event handle is a kernel object reference; signalling and waiting
// on it are thread-safe by design.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    pub(crate) fn new() -> Result<Self, AudioError> {
        // SAFETY: unnamed auto-reset event, not signalled; closed in Drop.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map(Self)
            .ctx("event")
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }

    pub(crate) fn set(&self) {
        // SAFETY: the handle is valid until Drop.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: closes the handle this value owns, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Waits for any of `events`; `Some(index)` of the one signalled, `None` on timeout.
pub(crate) fn wait_any(events: &[HANDLE], timeout: Duration) -> Option<usize> {
    let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    // SAFETY: every handle is a live event owned by the caller.
    let r: WAIT_EVENT = unsafe { WaitForMultipleObjects(events, false, ms) };
    let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (i < events.len()).then_some(i)
}

/// MMCSS registration of the calling thread as audio work, undone on drop.
#[derive(Debug)]
pub(crate) struct Mmcss(Option<HANDLE>);

impl Mmcss {
    pub(crate) fn enter() -> Self {
        let mut index = 0u32;
        // SAFETY: registers the calling thread with the "Pro Audio" task.
        let h = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) };
        if let Err(e) = &h {
            tracing::warn!("audio thread runs without MMCSS priority: {e}");
        }
        Self(h.ok())
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: reverts the registration made by this thread in `enter`.
            let _ = unsafe { AvRevertMmThreadCharacteristics(h) };
        }
    }
}

/// The moment a WASAPI QPC position (100-ns units) refers to.
pub(crate) fn instant_of_qpc(qpc_100ns: u64) -> Instant {
    let (mut now, mut freq) = (0i64, 0i64);
    // SAFETY: both write one i64 each; they cannot fail on Windows XP or later.
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    let instant = Instant::now();
    if freq <= 0 {
        return instant;
    }
    let now_100ns = (now as u128 * 10_000_000 / freq as u128) as u64;
    let age = Duration::from_nanos(now_100ns.saturating_sub(qpc_100ns).saturating_mul(100));
    instant.checked_sub(age).unwrap_or(instant)
}

/// Watches Windows' default communications device for one flow.
#[implement(IMMNotificationClient)]
struct DefaultWatch {
    flow: EDataFlow,
    changed: Arc<AtomicBool>,
    wake: Arc<Event>,
}

impl IMMNotificationClient_Impl for DefaultWatch_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        // Only flag and wake: Windows forbids blocking or re-entering the
        // enumerator from this callback.
        if flow == self.flow && role == ROLE {
            self.changed.store(true, Ordering::SeqCst);
            self.wake.set();
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Registration of a `DefaultWatch`; unregistered on drop.
pub(crate) struct Watch {
    en: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Watch {
    pub(crate) fn register(
        en: &IMMDeviceEnumerator,
        flow: EDataFlow,
        changed: Arc<AtomicBool>,
        wake: Arc<Event>,
    ) -> Result<Self, AudioError> {
        let client: IMMNotificationClient = DefaultWatch {
            flow,
            changed,
            wake,
        }
        .into();
        // SAFETY: registers a live COM object; unregistered in Drop.
        unsafe { en.RegisterEndpointNotificationCallback(&client) }.ctx("device watch")?;
        Ok(Self {
            en: en.clone(),
            client,
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: balances the registration in `register`.
        let _ = unsafe { self.en.UnregisterEndpointNotificationCallback(&self.client) };
    }
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Watch")
    }
}
