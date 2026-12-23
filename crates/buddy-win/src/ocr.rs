//! On-device text recognition with Windows.Media.Ocr. Nothing leaves the PC.
//! It reads what UI Automation can't: canvases, games, images, remote desktops.

use std::time::Duration;

use buddy_core::Rect;
use serde::Serialize;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use crate::capture::Frame;
use crate::worker::{Worker, WorkerError};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrWord {
    pub text: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrLine {
    pub text: String,
    /// Bounds of all its words, physical pixels on the virtual desktop.
    pub rect: Rect,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    #[error(transparent)]
    Worker(#[from] WorkerError),
    #[error("text recognition failed: {0}")]
    Os(#[from] windows::core::Error),
    #[error("the image is too large for text recognition ({0} px; limit {1})")]
    TooLarge(u32, u32),
}

struct Engine {
    engine: OcrEngine,
    language: String,
    max_dimension: u32,
}

fn init() -> Result<Engine, String> {
    // SAFETY: this worker thread joins the MTA once, before any WinRT call.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|e| e.to_string())?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        "no OCR language is installed; add one under Settings > Time & language > Language"
            .to_owned()
    })?;
    let language = engine
        .RecognizerLanguage()
        .and_then(|l| l.LanguageTag())
        .map(|t| t.to_string_lossy())
        .unwrap_or_default();
    let max_dimension = OcrEngine::MaxImageDimension().unwrap_or(4096);
    Ok(Engine {
        engine,
        language,
        max_dimension,
    })
}

/// Nearest-neighbour enlargement, for re-reading a small region.
fn upscale(frame: &Frame, factor: u32) -> (u32, u32, Vec<u8>) {
    if factor <= 1 {
        return (frame.width, frame.height, frame.bgra.clone());
    }
    let (w, h) = (frame.width * factor, frame.height * factor);
    let src_stride = frame.width as usize * 4;
    let mut out = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h as usize {
        let sy = y / factor as usize;
        let src = &frame.bgra[sy * src_stride..(sy + 1) * src_stride];
        let dst = &mut out[y * w as usize * 4..(y + 1) * w as usize * 4];
        for (x, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let sx = x / factor as usize * 4;
            px.copy_from_slice(&src[sx..sx + 4]);
        }
    }
    (w, h, out)
}

fn recognize(engine: &Engine, frame: &Frame, factor: u32) -> Result<Vec<OcrLine>, OcrError> {
    let (w, h, pixels) = upscale(frame, factor);
    if w.max(h) > engine.max_dimension {
        return Err(OcrError::TooLarge(w.max(h), engine.max_dimension));
    }
    let buffer = CryptographicBuffer::CreateFromByteArray(&pixels)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
    )?;
    let result = engine.engine.RecognizeAsync(&bitmap)?.join()?;
    let to_screen = |r: windows::Foundation::Rect| {
        let f = factor as f32;
        Rect::new(
            frame.origin.x + (r.X / f).floor() as i32,
            frame.origin.y + (r.Y / f).floor() as i32,
            (r.Width / f).ceil() as i32,
            (r.Height / f).ceil() as i32,
        )
    };
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            words.push(OcrWord {
                text: word.Text()?.to_string_lossy(),
                rect: to_screen(word.BoundingRect()?),
            });
        }
        let Some(first) = words.first().map(|w| w.rect) else {
            continue;
        };
        let rect = words.iter().fold(first, |acc, w| {
            Rect::from_ltrb(
                acc.x.min(w.rect.x),
                acc.y.min(w.rect.y),
                acc.right().max(w.rect.right()),
                acc.bottom().max(w.rect.bottom()),
            )
        });
        lines.push(OcrLine {
            text: line.Text()?.to_string_lossy(),
            rect,
            words,
        });
    }
    let _ = bitmap.Close();
    Ok(lines)
}

/// Reads text from frames on its own thread.
#[derive(Debug)]
pub struct Reader {
    worker: Worker<Engine>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self {
            worker: Worker::new("ocr", init),
        }
    }

    /// The OCR language in use, e.g. `en-US`.
    pub async fn language(&self) -> Result<String, OcrError> {
        Ok(self
            .worker
            .run(Duration::from_secs(5), |e| e.language.clone())
            .await?)
    }

    /// Text lines in `frame`. Use `upscale` 1 for a whole screen; 2-3 only for
    /// a small crop (see the measurements in tests/known_window.rs).
    pub async fn read(&self, frame: Frame, upscale: u32) -> Result<Vec<OcrLine>, OcrError> {
        self.worker
            .run(Duration::from_secs(8), move |e| {
                recognize(e, &frame, upscale.clamp(1, 3))
            })
            .await?
    }
}
