//! Text recognition with Windows' built-in OCR engine (Windows.Media.Ocr).
//!
//! It ships with Windows, needs no model download, and reads a small region
//! in a few milliseconds, versus the old EasyOCR/PyTorch setup that pinned
//! the CPU and added ~200MB to the exe.

use crate::capture::Frame;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::core::HSTRING;

/// Regions are upscaled until they're about this tall. Game text is often
/// only a quarter of the region's height, and the engine needs it ~30px+.
const TARGET_HEIGHT: u32 = 160;
/// Upscaling stops before the image passes this many pixels, so wide regions
/// don't cost much more CPU than before.
const MAX_PIXELS: u32 = 200_000;

pub struct Ocr {
    engine: OcrEngine,
    max_dim: u32,
}

/// Ways of preparing the image. The plain one is tried first; the others
/// only run when it reads nothing.
#[derive(Clone, Copy, Debug)]
pub enum Pass {
    Plain,
    /// Grey by how white each pixel is, inverted: white text on a coloured
    /// button becomes dark text on light, which the engine reads far better.
    Whiteness,
    /// Plain greyscale, inverted, for light text on dark backgrounds.
    Inverted,
}

impl Ocr {
    pub fn new() -> Result<Self, String> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from("en-US"))?))
            .map_err(|e| format!("Windows OCR isn't available: {e}. Install an OCR language pack in Settings → Time & language."))?;
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(10_000);
        Ok(Self { engine, max_dim })
    }

    /// Recognised text, lines joined with newlines. Screens that read fine
    /// plain cost no extra time; the other passes only run on a blank read.
    pub fn read(&self, frame: &Frame) -> Result<String, String> {
        for pass in [Pass::Plain, Pass::Whiteness, Pass::Inverted] {
            let text = self.read_pass(frame, pass)?;
            if !text.trim().is_empty() {
                return Ok(text);
            }
        }
        Ok(String::new())
    }

    pub fn read_pass(&self, frame: &Frame, pass: Pass) -> Result<String, String> {
        let k = TARGET_HEIGHT.div_ceil(frame.h.max(1)).clamp(1, 4);
        let k = k.min(self.max_dim / frame.w.max(frame.h).max(1));
        let area = frame.w.max(1) * frame.h.max(1);
        let k = (1..=k).rev().find(|k| area * k * k <= MAX_PIXELS).unwrap_or(1);
        let mut f = frame.upscale(k);
        match pass {
            Pass::Plain => {}
            Pass::Whiteness => grey(&mut f, |r, g, b| 255 - r.min(g).min(b)),
            Pass::Inverted => grey(&mut f, |r, g, b| 255 - ((r as u32 * 3 + g as u32 * 6 + b as u32) / 10) as u8),
        }
        self.recognize(&f).map_err(|e| format!("OCR failed: {e}"))
    }

    fn recognize(&self, f: &Frame) -> windows::core::Result<String> {
        let buf = CryptographicBuffer::CreateFromByteArray(&f.bgra)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Bgra8, f.w as i32, f.h as i32)?;
        let result = self.engine.RecognizeAsync(&bmp)?.join()?;
        let mut out = Vec::new();
        for line in result.Lines()? {
            out.push(line.Text()?.to_string());
        }
        Ok(out.join("
"))
    }
}

fn grey(f: &mut Frame, v: impl Fn(u8, u8, u8) -> u8) {
    for px in f.bgra.chunks_exact_mut(4) {
        let g = v(px[2], px[1], px[0]);
        px[..3].fill(g);
    }
}
