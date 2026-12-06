//! Bounded, double-buffered asynchronous histogram readback on the caller's device.
use crate::{SourceTexture, readback::Readback, stages};
use anyhow::{Result, ensure};
use filter_core::{
    cpu_eval::{BASIC_ROWS, BasicAdjustments},
    histogram::{Histogram, WORDS},
};
use wgpu::util::DeviceExt;

const BYTES: u64 = (WORDS * 4) as u64;
pub const MAX_HISTOGRAM_EDGE: u32 = 2048;

/// Readback tag: edit generation and expected source pixel count.
#[derive(Clone, Copy)]
struct Job {
    generation: u64,
    pixels: u64,
}

pub struct GpuHistogram {
    pipeline: wgpu::ComputePipeline,
    params: wgpu::Buffer,
    curves: super::CurveBuffer,
    lut: crate::lut::FinishingGpu,
    counters: wgpu::Buffer,
    pass_layout: wgpu::BindGroupLayout,
    bindings: Option<(wgpu::TextureView, wgpu::BindGroup)>,
    stage_bindings: wgpu::BindGroup,
    readback: Readback<Job>,
}
impl GpuHistogram {
    pub fn new(device: &wgpu::Device) -> Result<Self> {
        Self::with_lut_cache(device, &crate::LutCache::new(device)?)
    }
    /// Like [`Self::new`], sharing an existing LUT texture on the same device.
    pub fn with_lut_cache(device: &wgpu::Device, cache: &crate::LutCache) -> Result<Self> {
        ensure_limits(device)?;
        let pass_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("histogram pass bindings"),
            entries: &[
                stages::source_texture(0),
                stages::uniform(1, wgpu::ShaderStages::COMPUTE, None),
                stages::storage(2),
            ],
        });
        let (pipeline, stage_layout) = stages::compute_pipeline(
            device,
            "edited preview histogram",
            include_str!("histogram.wgsl"),
            &pass_layout,
        );
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("histogram adjustments"),
            contents: bytemuck::cast_slice(&params_rows(&BasicAdjustments::default(), [1.0; 2])),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let counters = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("histogram counters"),
            size: BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let curves = super::CurveBuffer::new(device, "histogram tone curves");
        let lut =
            crate::lut::FinishingGpu::new(device, "histogram Finishing params", cache.clone());
        let stage_bindings = stages::bind_group(
            device,
            &stage_layout,
            "histogram stage bindings",
            crate::stage_resources(&curves, &lut),
        );
        Ok(Self {
            pipeline,
            params,
            curves,
            lut,
            counters,
            pass_layout,
            bindings: None,
            stage_bindings,
            readback: Readback::new(device, "Histogram", BYTES),
        })
    }

    /// Release the cached source binding; already submitted jobs remain readable.
    pub fn clear_source(&mut self) {
        self.bindings = None;
    }
    /// Lattice uploads performed so far (diagnostics and tests).
    pub fn lut_uploads(&self) -> u64 {
        self.lut.uploads()
    }
    pub fn is_pending(&self) -> bool {
        self.readback.is_pending()
    }

    /// Returns false when both readback slots are busy, leaving the caller free
    /// to coalesce to its latest desired generation. Never polls or waits.
    pub fn try_submit(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &SourceTexture,
        adjustments: &BasicAdjustments,
        generation: u64,
    ) -> Result<bool> {
        let groups = dispatch_groups(device, source)?;
        let job = Job {
            generation,
            pixels: u64::from(source.width) * u64::from(source.height),
        };
        self.lut.check(adjustments)?;
        self.bind_source(device, &source.view);
        let (_, bindings) = self.bindings.as_ref().expect("bound above");
        // Queue writes happen only once a readback slot is available.
        Ok(self.readback.submit(device, job, |readback| {
            self.lut.write(queue, adjustments);
            queue.write_buffer(
                &self.params,
                0,
                bytemuck::cast_slice(&params_rows(adjustments, source.placement.frame)),
            );
            self.curves.write(queue, adjustments);
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("histogram dispatch and copy"),
            });
            encoder.clear_buffer(&self.counters, 0, None);
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bindings, &[]);
                pass.set_bind_group(stages::GROUP, &self.stage_bindings, &[]);
                pass.dispatch_workgroups(groups[0], groups[1], 1);
            }
            encoder.copy_buffer_to_buffer(&self.counters, 0, readback, 0, BYTES);
            queue.submit([encoder.finish()]);
        }))
    }
    /// Bind `view` as the pass source, unless it is already bound.
    fn bind_source(&mut self, device: &wgpu::Device, view: &wgpu::TextureView) {
        if self.bindings.as_ref().is_some_and(|(old, _)| old == view) {
            return;
        }
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("histogram source and counters"),
            layout: &self.pass_layout,
            entries: &stages::entries([
                wgpu::BindingResource::TextureView(view),
                self.params.as_entire_binding(),
                self.counters.as_entire_binding(),
            ]),
        });
        self.bindings = Some((view.clone(), group));
    }

    /// Call after the app's ordinary nonblocking device poll. Each returned slot
    /// is unmapped after successful mapping; failed buffers are replaced on the
    /// next submission. Tags let the caller reject superseded results.
    pub fn collect(&mut self) -> Vec<(u64, Result<Histogram>)> {
        self.readback
            .collect(|mapped, job| {
                let words: Vec<u32> = mapped
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes(*b))
                    .collect();
                let histogram = Histogram::from_words(&words)?;
                ensure!(
                    histogram.total_pixels() == job.pixels,
                    "Histogram pixel total differs from source"
                );
                Ok(histogram)
            })
            .into_iter()
            .map(|(job, result)| (job.generation, result))
            .collect()
    }
}

/// Fails unless the device can run the histogram pass.
fn ensure_limits(device: &wgpu::Device) -> Result<()> {
    let limits = device.limits();
    let buffers = limits.max_buffer_size >= BYTES
        && limits.max_storage_buffer_binding_size >= BYTES
        && limits.max_compute_workgroup_storage_size >= BYTES as u32;
    let workgroup = limits.max_compute_invocations_per_workgroup >= 256
        && limits.max_compute_workgroup_size_x >= 16
        && limits.max_compute_workgroup_size_y >= 16;
    ensure!(
        buffers && workgroup,
        "Device limits cannot support the preview histogram"
    );
    super::ensure_curve_limits(device)
}

/// The 16x16 workgroups covering `source`, checked against the size limits.
fn dispatch_groups(device: &wgpu::Device, source: &SourceTexture) -> Result<[u32; 2]> {
    ensure!(
        source.width.max(source.height) <= MAX_HISTOGRAM_EDGE,
        "Histogram source must be a preview of at most 2048px per edge"
    );
    let groups = [source.width.div_ceil(16), source.height.div_ceil(16)];
    ensure!(
        groups[0].max(groups[1]) <= device.limits().max_compute_workgroups_per_dimension,
        "Histogram exceeds granted compute dispatch limits"
    );
    Ok(groups)
}

/// `HistogramParams`: the basic rows, then the full source size in pixels.
fn params_rows(adjustments: &BasicAdjustments, frame: [f32; 2]) -> [[f32; 4]; BASIC_ROWS + 1] {
    let mut rows = [[0.0; 4]; BASIC_ROWS + 1];
    rows[..BASIC_ROWS].copy_from_slice(adjustments.uniform_rows());
    rows[BASIC_ROWS] = [frame[0], frame[1], 0.0, 0.0];
    rows
}

#[cfg(test)]
#[path = "../tests/unit/histogram_tests.rs"]
mod tests;
