//! Visual fallback routing. OCR accepts only a caller-provided canvas image.

use crate::classifier::{self, Role};
use crate::dom::NodeId;
use crate::snapshot::{CanvasReading, Handoff, SemanticSnapshot};
use crate::{BrowserError, Result};

const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 4_096;
const MAX_CANVAS_READINGS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasTarget {
    document_id: u64,
    revision: u64,
    node: NodeId,
}

impl CanvasTarget {
    pub fn node_id(&self) -> NodeId {
        self.node
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallback {
    None,
    Canvas(Vec<CanvasTarget>),
    HumanHandoff(Handoff),
}

pub trait CanvasOcr {
    fn recognize_png(&self, png: &[u8]) -> Result<String>;
}

impl SemanticSnapshot {
    pub fn fallback(&self) -> Fallback {
        if let Some(handoff) = self.handoff() {
            return Fallback::HumanHandoff(handoff);
        }
        let canvases: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| {
                node.role == Role::Canvas && !self.ocr.iter().any(|reading| reading.node == node.id)
            })
            .take(MAX_CANVAS_READINGS.saturating_sub(self.ocr.len()))
            .map(|node| CanvasTarget {
                document_id: self.document_id,
                revision: self.revision,
                node: node.id,
            })
            .collect();
        if canvases.is_empty() {
            Fallback::None
        } else {
            Fallback::Canvas(canvases)
        }
    }

    /// Accepts a trusted canvas crop for this snapshot only. The engine never
    /// obtains pixels from the network or runs OCR on a detected challenge.
    pub fn add_canvas_ocr(
        &mut self,
        target: CanvasTarget,
        png: &[u8],
        ocr: &impl CanvasOcr,
    ) -> Result<()> {
        if !matches!(self.fallback(), Fallback::Canvas(targets) if targets.contains(&target)) {
            return Err(BrowserError::invalid_input(
                "OCR requires a current, eligible canvas",
            ));
        }
        validate_png(png)?;
        let raw = ocr.recognize_png(png)?;
        let text = classifier::sanitize_text(&raw, &mut self.page.redacted_fields);
        self.ocr.push(CanvasReading {
            node: target.node,
            text,
        });
        self.ocr.sort_by_key(|reading| reading.node);
        Ok(())
    }

    pub fn canvas_text(&self, node: NodeId) -> Option<&str> {
        self.ocr
            .iter()
            .find(|reading| reading.node == node)
            .map(|reading| reading.text.as_str())
    }
}

fn validate_png(png: &[u8]) -> Result<()> {
    let header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    if png.len() < 33 || png.len() > MAX_PNG_BYTES || !png.starts_with(header) {
        return Err(BrowserError::invalid_input(
            "canvas image must be a bounded PNG",
        ));
    }
    let width = u32::from_be_bytes(png[16..20].try_into().expect("PNG width"));
    let height = u32::from_be_bytes(png[20..24].try_into().expect("PNG height"));
    if !(1..=MAX_IMAGE_DIMENSION).contains(&width) || !(1..=MAX_IMAGE_DIMENSION).contains(&height) {
        return Err(BrowserError::invalid_input(
            "canvas image dimensions exceed the OCR limit",
        ));
    }
    Ok(())
}

#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsOcr;

#[cfg(windows)]
impl CanvasOcr for WindowsOcr {
    fn recognize_png(&self, png: &[u8]) -> Result<String> {
        validate_png(png)?;
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("true-ai-canvas-ocr".into())
                .spawn_scoped(scope, || windows_ocr(png))?
                .join()
                .map_err(|_| BrowserError::invalid_input("Windows OCR worker exited"))?
                .map_err(|error| BrowserError::invalid_input(format!("Windows OCR: {error}")))
        })
    }
}

#[cfg(windows)]
fn windows_ocr(png: &[u8]) -> windows::core::Result<String> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // This worker initialized WinRT and drops all WinRT objects first.
            unsafe { RoUninitialize() };
        }
    }

    // The dedicated worker starts without an existing apartment.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _apartment = Apartment;
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
    writer.WriteBytes(png)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder =
        BitmapDecoder::CreateWithIdAsync(BitmapDecoder::PngDecoderId()?, &stream)?.join()?;
    let bitmap = decoder
        .GetSoftwareBitmapConvertedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore)?
        .join()?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    Ok(result.Text()?.to_string())
}
