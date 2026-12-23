//! On-device text recognition with Windows.Media.Ocr. Nothing leaves the PC.
//! It reads what UI Automation can't: canvases, games, images, remote desktops.

use std::time::Duration;

use crate::com::Mta;
use buddy_core::Rect;
use serde::Serialize;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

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
    /// Last: leaves the apartment after the engine is released.
    _com: Mta,
}

fn init() -> Result<Engine, String> {
    let com = Mta::enter().map_err(|e| e.to_string())?;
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
        _com: com,
    })
}

/// How an image is resampled when it is enlarged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Filter {
    Nearest,
    Bilinear,
    CatmullRom,
    Lanczos3,
}

/// How a frame is prepared before recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Prep {
    /// Enlargement factor, 1 to 4.
    pub scale: u32,
    pub filter: Filter,
    /// Convert to grey first.
    pub gray: bool,
}

impl Prep {
    /// As captured.
    pub const RAW: Prep = Prep {
        scale: 1,
        filter: Filter::Nearest,
        gray: false,
    };

    /// For a whole screen. On 1,440 known lines (5 fonts, 8-14 pt, light and
    /// dark; tests/ocr_bench.rs) it read 94.2 % of characters and 79.5 % of
    /// number/symbol tokens exactly, against 83.0 % and 65.9 % as captured, in
    /// about 0.4 s. 3x was only 1-2 points better for twice the time; nearest-
    /// neighbour enlargement was far worse than smooth filters.
    pub const SCREEN: Prep = Prep {
        scale: 2,
        filter: Filter::CatmullRom,
        gray: false,
    };

    pub const fn scaled(scale: u32, filter: Filter) -> Prep {
        Prep {
            scale,
            filter,
            gray: false,
        }
    }
}

fn prepare(frame: &Frame, prep: Prep) -> (u32, u32, Vec<u8>) {
    let mut pixels = frame.bgra.clone();
    if prep.gray {
        for px in pixels.as_chunks_mut::<4>().0 {
            // Rec. 601 luma on BGRA.
            let l = ((px[2] as u32 * 299 + px[1] as u32 * 587 + px[0] as u32 * 114) / 1000) as u8;
            *px = [l, l, l, 255];
        }
    }
    let scale = prep.scale.clamp(1, 4);
    if scale == 1 {
        return (frame.width, frame.height, pixels);
    }
    let (w, h) = (frame.width * scale, frame.height * scale);
    let img = image::RgbaImage::from_raw(frame.width, frame.height, pixels)
        .expect("frame size matches its buffer");
    let filter = match prep.filter {
        Filter::Nearest => image::imageops::FilterType::Nearest,
        Filter::Bilinear => image::imageops::FilterType::Triangle,
        Filter::CatmullRom => image::imageops::FilterType::CatmullRom,
        Filter::Lanczos3 => image::imageops::FilterType::Lanczos3,
    };
    // The channel order doesn't matter to resampling, so BGRA passes as RGBA.
    let big = image::imageops::resize(&img, w, h, filter);
    (w, h, big.into_raw())
}

fn recognize(engine: &Engine, frame: &Frame, prep: Prep) -> Result<Vec<OcrLine>, OcrError> {
    let (w, h, pixels) = prepare(frame, prep);
    let factor = w / frame.width.max(1);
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

    /// Text lines in `frame`, prepared as `prep` says.
    pub async fn read(&self, frame: Frame, prep: Prep) -> Result<Vec<OcrLine>, OcrError> {
        self.worker
            .run(Duration::from_secs(8), move |e| recognize(e, &frame, prep))
            .await?
    }
}
