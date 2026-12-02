//! GPU storage for the Finishing `.cube` LUT: an `Rgba16Float` 3D texture read only
//! with `textureLoad` (see `lut.wgsl`), and the 80-byte `FinishParams` uniform it shares
//! with the vignette (`vignette.wgsl`).
use anyhow::{Result, ensure};
use filter_core::{
    cpu_eval::{BasicAdjustments, FinishRows},
    lut::{CubeLut, LUT_MAX_SIZE},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

/// Bytes of the `FinishParams` uniform.
pub(crate) const PARAM_BYTES: u64 = std::mem::size_of::<FinishRows>() as u64;
const F16_ONE: u16 = 0x3c00;

pub(crate) fn ensure_lut_limits(device: &wgpu::Device) -> Result<()> {
    ensure!(
        device.limits().max_texture_dimension_3d >= LUT_MAX_SIZE as u32,
        "Device cannot allocate a {LUT_MAX_SIZE}^3 LUT texture"
    );
    Ok(())
}
/// Reject a lattice the device cannot hold. Never panics.
pub(crate) fn ensure_lut_size(size: usize, max_dimension: u32) -> Result<()> {
    ensure!(
        size <= max_dimension as usize,
        "A {size}^3 LUT exceeds the device 3D texture limit of {max_dimension}"
    );
    Ok(())
}
pub(crate) fn param_buffer(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: PARAM_BYTES,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
/// A 3D `Rgba16Float` texture of `size` cells per edge.
pub(crate) fn lut_texture(device: &wgpu::Device, label: &str, size: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: size,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}
pub(crate) fn lut_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D3),
        ..Default::default()
    })
}
/// Expand the RGB f16 lattice to RGBA16F with alpha 1 (at most 2.2 MiB).
fn staging(lut: &CubeLut) -> Vec<u16> {
    let mut out = Vec::with_capacity(lut.texels().len() / 3 * 4);
    for rgb in lut.texels().as_chunks::<3>().0 {
        out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], F16_ONE]);
    }
    out
}
/// Upload the lattice into the `[0, N)^3` corner of `texture`. A queue write has
/// no row alignment requirement and never blocks.
pub(crate) fn write_lattice(queue: &wgpu::Queue, texture: &wgpu::Texture, lut: &CubeLut) {
    let n = lut.size() as u32;
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&staging(lut)),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8 * n),
            rows_per_image: Some(n),
        },
        wgpu::Extent3d {
            width: n,
            height: n,
            depth_or_array_layers: n,
        },
    );
}
pub(crate) fn write_params(queue: &wgpu::Queue, buffer: &wgpu::Buffer, rows: &FinishRows) {
    queue.write_buffer(buffer, 0, bytemuck::cast_slice(rows));
}

/// A fixed-capacity (65^3) LUT texture that long-lived consumers on one device
/// share (the app passes the viewport's cache to its histogram and probe), so a
/// loaded LUT allocates and uploads once. Bind groups hold the view for the
/// cache's lifetime, so they never go stale: a smaller LUT uploads into the
/// sub-extent and `textureLoad` never leaves it.
///
/// Sharing is safe on one queue because every consumer writes the lattice it
/// needs immediately before its own submission: work already submitted keeps
/// the lattice it was recorded with.
#[derive(Clone)]
pub struct LutCache(Arc<Lattice>);
struct Lattice {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    uploaded: Mutex<Option<Arc<CubeLut>>>,
    uploads: AtomicU64,
}
impl LutCache {
    /// Fails if the device cannot allocate a 65^3 3D texture.
    pub fn new(device: &wgpu::Device) -> Result<Self> {
        ensure_lut_limits(device)?;
        let texture = lut_texture(device, "shared LUT", LUT_MAX_SIZE as u32);
        Ok(Self(Arc::new(Lattice {
            view: lut_view(&texture),
            texture,
            uploaded: Mutex::new(None),
            uploads: AtomicU64::new(0),
        })))
    }
    /// Lattice uploads performed so far (diagnostics and tests).
    pub fn uploads(&self) -> u64 {
        self.0.uploads.load(Ordering::Relaxed)
    }
    /// Upload `lut` unless it is already resident (by `Arc`, then by content).
    fn upload(&self, queue: &wgpu::Queue, lut: &Arc<CubeLut>) {
        let mut uploaded = self
            .0
            .uploaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if uploaded
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, lut) || old.same_lattice(lut))
        {
            return;
        }
        write_lattice(queue, &self.0.texture, lut);
        // Holding the Arc keeps ptr_eq safe against address reuse.
        *uploaded = Some(Arc::clone(lut));
        self.0.uploads.fetch_add(1, Ordering::Relaxed);
    }
}

/// One consumer's Finishing params over a (possibly shared) [`LutCache`].
pub(crate) struct FinishingGpu {
    cache: LutCache,
    params: wgpu::Buffer,
    max_dimension: u32,
}
impl FinishingGpu {
    pub(crate) fn new(device: &wgpu::Device, label: &str, cache: LutCache) -> Self {
        Self {
            cache,
            params: param_buffer(device, label),
            max_dimension: device.limits().max_texture_dimension_3d,
        }
    }
    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.cache.0.view
    }
    pub(crate) fn params(&self) -> &wgpu::Buffer {
        &self.params
    }
    pub(crate) fn cache(&self) -> &LutCache {
        &self.cache
    }
    /// Number of lattice uploads to the cache so far.
    pub(crate) fn uploads(&self) -> u64 {
        self.cache.uploads()
    }
    #[cfg(test)]
    pub(crate) fn set_max_dimension(&mut self, max: u32) {
        self.max_dimension = max;
    }
    /// Reject a lattice the device cannot hold. Never panics or writes.
    pub(crate) fn check(&self, adjustments: &BasicAdjustments) -> Result<()> {
        match adjustments.lut() {
            Some(stage) => ensure_lut_size(stage.lut.size(), self.max_dimension),
            None => Ok(()),
        }
    }
    /// Write the 80-byte Finishing params always, and the lattice only when it
    /// is not already resident. Without an active LUT, or for a lattice that
    /// fails [`Self::check`], the LUT stage is flagged off while the vignette
    /// rows are still written. Call right before the submission that uses them.
    pub(crate) fn write(&self, queue: &wgpu::Queue, adjustments: &BasicAdjustments) {
        let mut rows = adjustments.finish_rows();
        if let Some(stage) = adjustments.lut() {
            if self.check(adjustments).is_ok() {
                self.cache.upload(queue, &stage.lut);
            } else {
                rows[..3].fill([0.0; 4]);
            }
        }
        write_params(queue, &self.params, &rows);
    }
    /// [`Self::write`], reporting a lattice beyond the device limit as an error.
    pub(crate) fn set(&self, queue: &wgpu::Queue, adjustments: &BasicAdjustments) -> Result<()> {
        let checked = self.check(adjustments);
        self.write(queue, adjustments);
        checked
    }
}

#[cfg(test)]
#[path = "../tests/unit/lut_tests.rs"]
mod tests;
