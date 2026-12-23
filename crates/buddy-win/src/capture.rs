//! Screen capture through Windows.Graphics.Capture, one frame on demand.
//!
//! Each capture starts a fresh session, so the frame always shows the screen as
//! it is *after* the request (never a stale frame from before an action). The
//! mouse pointer is left out. The Direct3D device lives on the capture worker
//! thread and is reused between captures.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use buddy_core::{Point, Rect};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, factory};

use crate::com::Mta;
use crate::display::Monitor;
use crate::worker::{Worker, WorkerError};

/// A captured image: BGRA, 4 bytes per pixel, rows packed (stride = width * 4).
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// Where pixel (0, 0) is on the virtual desktop.
    pub origin: Point,
    pub captured_at: Instant,
}

/// No picture: what a look that crossed from another process carries (the
/// pixels stay where the look was taken).
impl Default for Frame {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            bgra: Vec::new(),
            origin: Point::default(),
            captured_at: Instant::now(),
        }
    }
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Frame {
    /// The screen area this frame shows.
    pub fn screen_rect(&self) -> Rect {
        Rect::new(
            self.origin.x,
            self.origin.y,
            self.width as i32,
            self.height as i32,
        )
    }

    /// The part of the frame inside `area` (virtual-desktop pixels), keeping
    /// its screen position. None when they don't overlap.
    /// Paints `area` (virtual-desktop pixels) black: what Buddy must not see.
    pub fn blank(&mut self, area: Rect) {
        let Some(r) = self.screen_rect().intersect(area) else {
            return;
        };
        let (x0, y0) = (
            (r.x - self.origin.x) as usize,
            (r.y - self.origin.y) as usize,
        );
        let stride = self.width as usize * 4;
        for y in y0..y0 + r.h as usize {
            let start = y * stride + x0 * 4;
            for px in self.bgra[start..start + r.w as usize * 4]
                .as_chunks_mut::<4>()
                .0
            {
                *px = [0, 0, 0, 255];
            }
        }
    }

    pub fn crop(&self, area: Rect) -> Option<Frame> {
        let r = self.screen_rect().intersect(area)?;
        let (x0, y0) = (
            (r.x - self.origin.x) as usize,
            (r.y - self.origin.y) as usize,
        );
        let stride = self.width as usize * 4;
        let mut bgra = Vec::with_capacity(r.w as usize * r.h as usize * 4);
        for y in y0..y0 + r.h as usize {
            let start = y * stride + x0 * 4;
            bgra.extend_from_slice(&self.bgra[start..start + r.w as usize * 4]);
        }
        Some(Frame {
            width: r.w as u32,
            height: r.h as u32,
            bgra,
            origin: Point { x: r.x, y: r.y },
            captured_at: self.captured_at,
        })
    }

    /// BGRA of the pixel at a virtual-desktop position, if it is in the frame.
    pub fn pixel_at(&self, p: Point) -> Option<[u8; 4]> {
        if !self.screen_rect().contains(p) {
            return None;
        }
        let (x, y) = (
            (p.x - self.origin.x) as usize,
            (p.y - self.origin.y) as usize,
        );
        let i = (y * self.width as usize + x) * 4;
        self.bgra.get(i..i + 4).map(|s| [s[0], s[1], s[2], s[3]])
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("screen capture failed: {0}")]
    Os(#[from] windows::core::Error),
    #[error("no frame arrived within {0:?}")]
    NoFrame(Duration),
    #[error("the frame is {got:?} but the monitor is {want:?}; the display changed")]
    SizeMismatch { got: (u32, u32), want: (i32, i32) },
}

struct Device {
    d3d: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    /// Capture items by monitor handle. Creating one took ~62 ms of each
    /// ~100 ms capture (stage_timings_of_a_capture); an item stays valid while
    /// its monitor does. Any failure evicts it, so a monitor that went away or
    /// changed gets a fresh item.
    items: HashMap<isize, GraphicsCaptureItem>,
    /// Last: leaves the apartment after the WinRT objects are released.
    _com: Mta,
}

/// More cached monitors than any desk has: stale handles from monitors that
/// were unplugged and replugged are cleared rather than kept forever.
const MAX_CACHED_ITEMS: usize = 8;

fn create_device() -> Result<Device, String> {
    // WinRT capture objects live in the multithreaded apartment; join it
    // explicitly rather than rely on the implicit one.
    let com = Mta::enter().map_err(|e| e.to_string())?;
    if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        return Err("Windows.Graphics.Capture is not supported on this system".into());
    }
    let mut last = String::new();
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut d3d, mut context) = (None, None);
        // SAFETY: out-pointers are valid; no adapter or software module given.
        let made = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut context),
            )
        };
        match (made, d3d, context) {
            (Ok(()), Some(d3d), Some(context)) => {
                let winrt = (|| -> windows::core::Result<IDirect3DDevice> {
                    let dxgi: IDXGIDevice = d3d.cast()?;
                    // SAFETY: wraps a valid DXGI device for WinRT use.
                    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()
                })()
                .map_err(|e| e.to_string())?;
                return Ok(Device {
                    d3d,
                    context,
                    winrt,
                    items: HashMap::new(),
                    _com: com,
                });
            }
            (Err(e), ..) => last = e.to_string(),
            _ => last = "no device returned".into(),
        }
    }
    Err(format!("can't create a Direct3D device: {last}"))
}

fn new_item(monitor: &Monitor) -> Result<GraphicsCaptureItem, CaptureError> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: the handle came from EnumDisplayMonitors; Windows rejects a stale one.
    Ok(unsafe { interop.CreateForMonitor(monitor.handle.hmonitor())? })
}

/// One fresh frame of `monitor`, reusing its capture item when there is one.
fn grab(dev: &mut Device, monitor: &Monitor, wait: Duration) -> Result<Frame, CaptureError> {
    let key = monitor.handle.0;
    let cached = dev.items.get(&key).cloned();
    let reused = cached.is_some();
    let item = match cached {
        Some(item) => item,
        None => new_item(monitor)?,
    };
    let result = match grab_with(dev, &item, monitor, wait) {
        Ok(frame) => Ok((frame, item)),
        Err(e) => {
            dev.items.remove(&key);
            // A reused item may belong to a monitor that changed or went away:
            // one try with a fresh item tells that apart from a real failure.
            // Not after a frame timeout, whose wait is already spent.
            if reused && !matches!(e, CaptureError::NoFrame(_)) {
                let fresh = new_item(monitor)?;
                grab_with(dev, &fresh, monitor, wait).map(|frame| (frame, fresh))
            } else {
                Err(e)
            }
        }
    };
    let (frame, item) = result?;
    if dev.items.len() >= MAX_CACHED_ITEMS && !dev.items.contains_key(&key) {
        dev.items.clear();
    }
    dev.items.insert(key, item);
    Ok(frame)
}

/// Captures one frame through `item`: a new frame pool and session each time,
/// so the frame is always composed after this call began.
fn grab_with(
    dev: &Device,
    item: &GraphicsCaptureItem,
    monitor: &Monitor,
    wait: Duration,
) -> Result<Frame, CaptureError> {
    let size = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &dev.winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )?;
    let (tx, rx) = mpsc::sync_channel(1);
    pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        let _ = tx.try_send(());
        Ok(())
    }))?;
    let session = pool.CreateCaptureSession(item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    // Not available on older Windows 10; the yellow border then shows briefly.
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;

    let result = (|| {
        rx.recv_timeout(wait)
            .map_err(|_| CaptureError::NoFrame(wait))?;
        let frame = pool.TryGetNextFrame()?;
        let captured_at = Instant::now();
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the surface is a D3D11 texture created on our device.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let out = read_texture(dev, &texture);
        let _ = frame.Close();
        let (width, height, bgra) = out?;
        if (width as i32, height as i32) != (monitor.rect.w, monitor.rect.h) {
            return Err(CaptureError::SizeMismatch {
                got: (width, height),
                want: (monitor.rect.w, monitor.rect.h),
            });
        }
        Ok(Frame {
            width,
            height,
            bgra,
            origin: Point {
                x: monitor.rect.x,
                y: monitor.rect.y,
            },
            captured_at,
        })
    })();
    let _ = session.Close();
    let _ = pool.Close();
    result
}

fn read_texture(
    dev: &Device,
    texture: &ID3D11Texture2D,
) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out-pointer.
    unsafe { texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    // SAFETY: a CPU-readable copy with the same size and format; all pointers valid.
    unsafe { dev.d3d.CreateTexture2D(&desc, None, Some(&mut staging))? };
    let staging = staging.ok_or(CaptureError::NoFrame(Duration::ZERO))?;
    let (w, h) = (desc.Width as usize, desc.Height as usize);
    let mut bgra = vec![0u8; w * h * 4];
    // SAFETY: copy then map the staging texture; reads stay inside RowPitch * Height,
    // and the texture is unmapped before it is dropped.
    unsafe {
        dev.context.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        dev.context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let src = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..h {
            std::ptr::copy_nonoverlapping(
                src.add(row * pitch),
                bgra.as_mut_ptr().add(row * w * 4),
                w * 4,
            );
        }
        dev.context.Unmap(&staging, 0);
    }
    Ok((w as u32, h as u32, bgra))
}

/// Captures monitors on its own thread. Cheap to clone the result, not the capturer.
#[derive(Debug)]
pub struct Capturer {
    worker: Worker<Device>,
}

impl Default for Capturer {
    fn default() -> Self {
        Self::new()
    }
}

impl Capturer {
    pub fn new() -> Self {
        Self {
            worker: Worker::new("capture", create_device),
        }
    }

    /// One fresh frame of `monitor`.
    pub async fn monitor(&self, monitor: &Monitor) -> Result<Frame, CaptureError> {
        const FRAME_WAIT: Duration = Duration::from_millis(1500);
        let m = monitor.clone();
        self.worker
            .run(FRAME_WAIT + Duration::from_millis(1000), move |dev| {
                grab(dev, &m, FRAME_WAIT)
            })
            .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where one capture's time goes: session setup, waiting for the first
    /// frame, and copying it off the GPU. Diagnostic; prints only timings.
    #[test]
    #[ignore = "captures the real screen; diagnostic"]
    fn stage_timings_of_a_capture() {
        assert!(crate::ensure_per_monitor_v2());
        let monitor = crate::monitors().remove(0);
        let _com = Mta::enter().unwrap();
        let dev = create_device().unwrap();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        for round in 0..8 {
            let t0 = Instant::now();
            let mut marks = Vec::new();
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().unwrap();
            // SAFETY: as in `grab`.
            let item: GraphicsCaptureItem =
                unsafe { interop.CreateForMonitor(monitor.handle.hmonitor()).unwrap() };
            marks.push(("item", Instant::now()));
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &dev.winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                1,
                item.Size().unwrap(),
            )
            .unwrap();
            marks.push(("pool", Instant::now()));
            let (tx, rx) = mpsc::sync_channel(1);
            pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                let _ = tx.try_send(());
                Ok(())
            }))
            .unwrap();
            let session = pool.CreateCaptureSession(&item).unwrap();
            marks.push(("session", Instant::now()));
            let _ = session.SetIsCursorCaptureEnabled(false);
            marks.push(("no cursor", Instant::now()));
            let _ = session.SetIsBorderRequired(false);
            marks.push(("no border", Instant::now()));
            session.StartCapture().unwrap();
            marks.push(("start", Instant::now()));
            let t1 = Instant::now();
            let mut prev = t0;
            let split: Vec<String> = marks
                .iter()
                .map(|(n, t)| {
                    let d = ms(*t - prev);
                    prev = *t;
                    format!("{n} {d:.1}")
                })
                .collect();
            eprintln!("  setup split: {}", split.join(" | "));
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let t2 = Instant::now();
            let frame = pool.TryGetNextFrame().unwrap();
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface().unwrap().cast().unwrap();
            // SAFETY: as in `grab`.
            let texture: ID3D11Texture2D = unsafe { access.GetInterface().unwrap() };
            read_texture(&dev, &texture).unwrap();
            let t3 = Instant::now();
            let _ = frame.Close();
            let _ = session.Close();
            let _ = pool.Close();
            let t4 = Instant::now();
            eprintln!(
                "round {round}: setup {:>6.1} | wait for first frame {:>6.1} | copy off GPU {:>5.1} | close {:>4.1} ms",
                ms(t1 - t0),
                ms(t2 - t1),
                ms(t3 - t2),
                ms(t4 - t3)
            );
        }
    }

    #[test]
    fn crop_keeps_pixels_and_screen_position() {
        // 4x3 frame at (-10, 5); pixel value = x + 10 * y in the blue channel.
        let mut bgra = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                bgra.extend_from_slice(&[x + 10 * y, 0, 0, 255]);
            }
        }
        let f = Frame {
            width: 4,
            height: 3,
            bgra,
            origin: Point { x: -10, y: 5 },
            captured_at: Instant::now(),
        };
        let c = f.crop(Rect::new(-9, 6, 2, 5)).unwrap(); // clipped to 2x2
        assert_eq!((c.width, c.height, c.origin), (2, 2, Point { x: -9, y: 6 }));
        assert_eq!(c.pixel_at(Point { x: -9, y: 6 }).unwrap()[0], 11);
        assert_eq!(c.pixel_at(Point { x: -8, y: 7 }).unwrap()[0], 22);
        assert!(f.crop(Rect::new(100, 100, 5, 5)).is_none());
    }

    #[test]
    fn blanking_paints_only_the_given_area_black() {
        let mut f = Frame {
            width: 4,
            height: 3,
            bgra: vec![200; 4 * 3 * 4],
            origin: Point { x: 10, y: 20 },
            captured_at: Instant::now(),
        };
        // Partly off the frame: clipped.
        f.blank(Rect::new(12, 21, 10, 10));
        for y in 0..3 {
            for x in 0..4 {
                let px = &f.bgra[(y * 4 + x) * 4..][..4];
                let black = x >= 2 && y >= 1;
                assert_eq!(px == [0, 0, 0, 255], black, "({x}, {y})");
            }
        }
        f.blank(Rect::new(0, 0, 5, 5)); // nowhere on it
        assert_eq!(f.bgra.iter().filter(|b| **b == 200).count(), 8 * 4);
    }
}
