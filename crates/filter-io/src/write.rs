//! Headless export output: format selection, optional area reduction, encoding
//! and atomic publication of a stream of rendered row bands. Rendering the bands
//! (for example `filter_gpu::TiledRenderer::render_bands`) is the caller's.
use crate::resize::{ExportResize, ResizeBands};
use crate::{JpegOptions, PngBitDepth, PngOptions, TiffBitDepth, TiffOptions, WebPOptions};
use anyhow::{Result, ensure};
use filter_core::Cancelled;
use half::f16;
use std::io::{Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub enum ExportFormat {
    Png(PngOptions),
    Jpeg(JpegOptions),
    WebP(WebPOptions),
    Tiff(TiffOptions),
}
impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png(_) => "png",
            Self::Jpeg(_) => "jpg",
            Self::WebP(_) => "webp",
            Self::Tiff(_) => "tiff",
        }
    }
    /// Every accepted filename extension, lowercase.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Png(_) => &["png"],
            Self::Jpeg(_) => &["jpg", "jpeg"],
            Self::WebP(_) => &["webp"],
            Self::Tiff(_) => &["tif", "tiff"],
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Png(options) => match options.bit_depth {
                PngBitDepth::Eight => "8-bit PNG",
                PngBitDepth::Sixteen => "16-bit PNG",
            },
            Self::Jpeg(_) => "JPEG",
            Self::WebP(_) => "Lossless WebP",
            Self::Tiff(options) => match options.bit_depth {
                TiffBitDepth::Eight => "8-bit TIFF",
                TiffBitDepth::Sixteen => "16-bit TIFF",
            },
        }
    }
    /// Require a filename extension matching the format (case-insensitive).
    pub fn validate_path(self, path: &Path) -> Result<()> {
        let extension = path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default();
        let valid = self
            .extensions()
            .iter()
            .any(|allowed| extension.eq_ignore_ascii_case(allowed));
        ensure!(
            valid,
            "{} export requires a filename ending in {}",
            self.label(),
            match self {
                Self::Png(_) => ".png",
                Self::Jpeg(_) => ".jpg or .jpeg",
                Self::WebP(_) => ".webp",
                Self::Tiff(_) => ".tif or .tiff",
            }
        );
        Ok(())
    }
}

/// Whether `error` is a requested cancellation ([`Cancelled`] anywhere in its
/// chain, including inside an `io::Error`) rather than a genuine failure.
pub fn is_cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(Cancelled::matches)
}

/// Encode `bands` (nonempty, full-width, top-to-bottom row bands of the
/// `source` image after adjustments) as `format`, reduced to `resize`, and
/// publish the file atomically at `path`. Cancellation (checked throughout
/// reduction, conversion and every output write) and failures before
/// publication leave an existing file untouched; cancellation reports
/// [`Cancelled`] (see [`is_cancelled`]).
pub fn write_export<'a>(
    path: &Path,
    format: ExportFormat,
    source: (u32, u32),
    resize: ExportResize,
    exif: Option<&[u8]>,
    bands: impl Iterator<Item = Result<Vec<[f16; 4]>>> + 'a,
    cancel: &'a AtomicBool,
) -> Result<()> {
    format.validate_path(path)?;
    let dimensions = resize.dimensions(source.0, source.1)?;
    let bands: Box<dyn Iterator<Item = Result<Vec<[f16; 4]>>> + 'a> = if dimensions == source {
        Box::new(bands)
    } else {
        Box::new(ResizeBands::new(bands, source, dimensions, cancel)?)
    };
    publish(path, cancel, |file| {
        // Buffer JPEG's small writes, checking cancellation throughout encoding too.
        let mut output =
            std::io::BufWriter::with_capacity(64 * 1024, CancelWriter::new(file, cancel));
        let cancelled = || cancel.load(Ordering::Relaxed);
        let (width, height) = dimensions;
        match format {
            ExportFormat::Png(options) => crate::write_srgb_png_cancellable(
                &mut output,
                width,
                height,
                exif,
                options,
                bands,
                cancelled,
            )?,
            ExportFormat::Jpeg(options) => crate::write_srgb8_jpeg_cancellable(
                &mut output,
                width,
                height,
                exif,
                options,
                bands,
                cancelled,
            )?,
            ExportFormat::WebP(options) => crate::write_srgb8_webp_cancellable(
                &mut output,
                width,
                height,
                exif,
                options,
                bands,
                cancelled,
            )?,
            ExportFormat::Tiff(options) => crate::write_srgb_tiff_cancellable(
                &mut output,
                width,
                height,
                options,
                bands,
                cancelled,
            )?,
        }
        output.flush()?;
        Ok(())
    })
}

/// Atomically publish what `write` produces at `path`, unless cancelled first.
/// A cancelled or failed write never replaces an existing destination.
pub fn publish(
    path: &Path,
    cancel: &AtomicBool,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), Cancelled);
    crate::file::publish(path, "export", || cancel.load(Ordering::Relaxed), write)
}

/// Fails every write, flush and seek with [`Cancelled`] once `cancel` is set.
pub struct CancelWriter<'a, W> {
    output: W,
    cancel: &'a AtomicBool,
}
impl<'a, W> CancelWriter<'a, W> {
    pub fn new(output: W, cancel: &'a AtomicBool) -> Self {
        Self { output, cancel }
    }
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Cancelled::io_error());
        }
        Ok(())
    }
}
impl<W: Seek> Seek for CancelWriter<'_, W> {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.check()?;
        self.output.seek(position)
    }
}
impl<W: Write> Write for CancelWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        self.output.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.check()?;
        self.output.flush()
    }
}

#[cfg(test)]
#[path = "../tests/unit/write_tests.rs"]
mod tests;
