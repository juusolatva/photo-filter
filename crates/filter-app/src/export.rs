use anyhow::{Context, Result};
use filter_core::cpu_eval::BasicAdjustments;
use filter_gpu::{TilePlan, TiledRenderer};
pub use filter_io::{DecodedImage, ExportFormat, ExportResize};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

/// An export captured when its save dialog closed: the source and adjustment
/// snapshot to render, and where and how to write it.
pub struct ExportSpec {
    pub source: Arc<DecodedImage>,
    pub adjustments: BasicAdjustments,
    pub path: PathBuf,
    pub format: ExportFormat,
    pub resize: ExportResize,
}

pub enum ExportResult {
    Saved(PathBuf),
    Cancelled,
    Failed(String),
}

pub struct ExportJob {
    total: u64,
    completed: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<ExportResult>,
}
impl ExportJob {
    pub fn start(
        device: wgpu::Device,
        queue: wgpu::Queue,
        spec: ExportSpec,
        ctx: eframe::egui::Context,
    ) -> Result<Self> {
        let (width, height) = (spec.source.buffer.width(), spec.source.buffer.height());
        spec.format.validate_path(&spec.path)?;
        spec.resize.dimensions(width, height)?;
        let plan = TilePlan::new(width, height, &device.limits(), 1024)?;
        let total = plan.tile_count() + 1;
        let completed = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, result) = mpsc::channel();
        let job = Self {
            total,
            completed: completed.clone(),
            cancel: cancel.clone(),
            result,
        };
        std::thread::Builder::new()
            .name("image-export".into())
            .spawn(move || {
                let work = ExportWork {
                    source: &spec.source.buffer,
                    exif: spec.source.exif_bytes.as_deref(),
                    adjustments: &spec.adjustments,
                    path: &spec.path,
                    format: spec.format,
                    resize: spec.resize,
                    plan,
                };
                let progress = Progress {
                    cancel: &cancel,
                    completed: &completed,
                };
                let message = match export_image(&device, &queue, &work, progress) {
                    Ok(()) => {
                        completed.fetch_add(1, Ordering::Relaxed);
                        ExportResult::Saved(spec.path)
                    }
                    // Only a requested cancellation reads as cancelled; a genuine
                    // failure racing the cancel request is still reported.
                    Err(error) if filter_io::is_cancelled(&error) => ExportResult::Cancelled,
                    Err(error) => ExportResult::Failed(format!("{error:#}")),
                };
                let _ = tx.send(message);
                ctx.request_repaint();
            })
            .context("Could not start export worker")?;
        Ok(job)
    }
    pub fn progress(&self) -> f32 {
        self.completed.load(Ordering::Relaxed) as f32 / self.total as f32
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelling(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn try_result(&self) -> Option<ExportResult> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(ExportResult::Failed(
                "Export worker stopped unexpectedly".into(),
            )),
        }
    }
}
impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One export's inputs, borrowed by the worker.
struct ExportWork<'a> {
    source: &'a filter_core::ImageBuffer,
    exif: Option<&'a [u8]>,
    adjustments: &'a BasicAdjustments,
    path: &'a std::path::Path,
    format: ExportFormat,
    resize: ExportResize,
    plan: TilePlan,
}

/// State shared with the UI: the cancel request and the completed tile count.
#[derive(Clone, Copy)]
struct Progress<'a> {
    cancel: &'a AtomicBool,
    completed: &'a AtomicU64,
}

/// Render the source tile by tile and write it as the format, reduced to the
/// resize. Headless: the GPU half is `TiledRenderer::render_bands`, the file
/// half `filter_io::write_export`.
fn export_image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    work: &ExportWork<'_>,
    progress: Progress<'_>,
) -> Result<()> {
    let ExportWork {
        source,
        exif,
        adjustments,
        path,
        format,
        resize,
        ref plan,
    } = *work;
    let renderer = TiledRenderer::new(device);
    let bands = renderer.render_bands(
        device,
        queue,
        source,
        adjustments,
        plan,
        progress.cancel,
        || {
            progress.completed.fetch_add(1, Ordering::Relaxed);
        },
    );
    filter_io::write_export(
        path,
        format,
        (source.width(), source.height()),
        resize,
        exif,
        bands,
        progress.cancel,
    )
}

#[cfg(test)]
#[path = "../tests/unit/export_tests.rs"]
mod tests;
