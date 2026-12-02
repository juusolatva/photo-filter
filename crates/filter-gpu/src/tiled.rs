//! One-tile-per-submit working-space basic adjustments and asynchronous, row-padded readback.
use crate::stages;
use anyhow::{Context, Result, bail, ensure};
use filter_core::Cancelled;
use filter_core::{
    ImageBuffer,
    cpu_eval::{BasicAdjustments, FinishRows},
    curve::CurveLut,
    lut::CubeLut,
};
use half::f16;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

const PIXEL_BYTES: u64 = 8;
const BAND_BUDGET: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Tiles respect granted texture/buffer limits and bound a CPU row band to 32 MiB
/// (or one scanline for exceptionally wide images). No full-image GPU allocation.
#[derive(Clone, Debug)]
pub struct TilePlan {
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
}
impl TilePlan {
    pub fn new(width: u32, height: u32, limits: &wgpu::Limits, max_edge: u32) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && max_edge > 0,
            "Invalid tile dimensions"
        );
        // Narrow the tile too when even a single preferred-width row will not fit.
        let buffer_width = (limits.max_buffer_size / 256 * 256 / PIXEL_BYTES)
            .min(u64::from(u32::MAX / 256 * 256 / 8)) as u32;
        let dispatch_edge = (u64::from(limits.max_compute_workgroups_per_dimension) * 8)
            .min(u64::from(u32::MAX)) as u32;
        let edge = max_edge
            .min(limits.max_texture_dimension_2d)
            .min(dispatch_edge);
        let tile_width = width.min(edge).min(buffer_width);
        ensure!(tile_width > 0, "Device cannot allocate 2D textures");
        let stride = padded_stride(tile_width);
        let buffer_rows = limits.max_buffer_size / stride;
        ensure!(
            buffer_rows > 0,
            "Device buffer limit cannot hold one padded tile row"
        );
        let band_rows = (BAND_BUDGET / (u64::from(width) * PIXEL_BYTES)).max(1);
        let tile_height = u64::from(height.min(edge)).min(buffer_rows).min(band_rows) as u32;
        Ok(Self {
            width,
            height,
            tile_width,
            tile_height,
        })
    }

    pub fn tiles(&self) -> impl Iterator<Item = Tile> + '_ {
        (0..self.height)
            .step_by(self.tile_height as usize)
            .flat_map(move |y| {
                (0..self.width)
                    .step_by(self.tile_width as usize)
                    .map(move |x| Tile {
                        x,
                        y,
                        width: self.tile_width.min(self.width - x),
                        height: self.tile_height.min(self.height - y),
                    })
            })
    }

    pub fn tile_count(&self) -> u64 {
        u64::from(self.width.div_ceil(self.tile_width))
            * u64::from(self.height.div_ceil(self.tile_height))
    }
}

fn padded_stride(width: u32) -> u64 {
    (u64::from(width) * PIXEL_BYTES).div_ceil(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
        * u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

/// The LUT texture shared by all tiles of an export, sized exactly N^3.
struct TiledLut {
    lut: Arc<CubeLut>,
    view: wgpu::TextureView,
}
/// Tile resources reused while the tile size stays the same (every interior
/// tile of an export): textures, the per-tile parameter buffer and their bind group.
struct PassResources {
    extent: wgpu::Extent3d,
    params_len: usize,
    input: wgpu::Texture,
    output: wgpu::Texture,
    uniform: wgpu::Buffer,
    group: wgpu::BindGroup,
}
/// Shared stage resources reused while the snapshot stays the same (every tile
/// of an export): curve tables, Finishing params and the LUT view.
struct StageResources {
    finish: FinishRows,
    curves: Option<Arc<CurveLut>>,
    lut_view: wgpu::TextureView,
    group: wgpu::BindGroup,
}
impl StageResources {
    fn matches(&self, adjustments: &BasicAdjustments, lut_view: &wgpu::TextureView) -> bool {
        let same_curves = match (&self.curves, adjustments.curves()) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || **a == **b,
            _ => false,
        };
        same_curves && self.finish == adjustments.finish_rows() && self.lut_view == *lut_view
    }
}
#[derive(Default)]
struct TileResources {
    pass: Option<PassResources>,
    stage: Option<StageResources>,
}
pub struct TiledRenderer {
    pipeline: wgpu::ComputePipeline,
    pass_layout: wgpu::BindGroupLayout,
    stage_layout: wgpu::BindGroupLayout,
    /// Bound when no LUT is active; its contents are never read.
    dummy_lut: wgpu::TextureView,
    /// Created once per distinct LUT, not per tile.
    lut: Mutex<Option<TiledLut>>,
    lut_uploads: AtomicU64,
    resources: Mutex<TileResources>,
}
impl TiledRenderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = super::pipeline_shader(device, include_str!("tiled.wgsl"));
        let pass_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile pass bindings"),
            entries: &[
                stages::source_texture(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba16Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                stages::uniform(2, wgpu::ShaderStages::COMPUTE, None),
            ],
        });
        let stage_layout = stages::layout(device);
        let layout = stages::pipeline_layout(device, "tile layout", &pass_layout, &stage_layout);
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("working-space tiled pipeline"),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let dummy = crate::lut::lut_texture(device, "inactive tile LUT", 1);
        Self {
            pipeline,
            pass_layout,
            stage_layout,
            dummy_lut: crate::lut::lut_view(&dummy),
            lut: Mutex::new(None),
            lut_uploads: AtomicU64::new(0),
            resources: Mutex::new(TileResources::default()),
        }
    }
    fn pass_resources(
        &self,
        device: &wgpu::Device,
        extent: wgpu::Extent3d,
        params_len: usize,
    ) -> PassResources {
        let texture = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage,
                view_formats: &[],
            })
        };
        let input = texture(
            "source tile",
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        let output = texture(
            "rendered tile",
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile parameters and global region"),
            size: params_len as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tile bindings"),
            layout: &self.pass_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &input.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &output.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        PassResources {
            extent,
            params_len,
            input,
            output,
            uniform,
            group,
        }
    }
    fn stage_resources(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adjustments: &BasicAdjustments,
        lut_view: wgpu::TextureView,
    ) -> StageResources {
        let finish = adjustments.finish_rows();
        let finish_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tile Finishing params"),
            contents: bytemuck::cast_slice(&finish),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let curves = super::curve_buffer(device, "tile tone curves");
        super::write_curves(queue, &curves, adjustments);
        let group = stages::bind_group(
            device,
            &self.stage_layout,
            "tile stage bindings",
            &curves,
            &lut_view,
            &finish_buffer,
        );
        StageResources {
            finish,
            curves: adjustments.curves().cloned(),
            lut_view,
            group,
        }
    }
    /// LUT textures created and uploaded so far (diagnostics and tests).
    pub fn lut_uploads(&self) -> u64 {
        self.lut_uploads.load(Ordering::Relaxed)
    }
    /// The texture view for `adjustments`, uploading the lattice only for a LUT
    /// that differs from the cached one (by `Arc`, then by content).
    fn lut_view(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adjustments: &BasicAdjustments,
    ) -> Result<wgpu::TextureView> {
        let Some(stage) = adjustments.lut() else {
            return Ok(self.dummy_lut.clone());
        };
        let size = stage.lut.size();
        crate::lut::ensure_lut_size(size, device.limits().max_texture_dimension_3d)?;
        let mut slot = self
            .lut
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = slot.as_ref().filter(|cached| {
            Arc::ptr_eq(&cached.lut, &stage.lut) || cached.lut.same_lattice(&stage.lut)
        }) {
            return Ok(cached.view.clone());
        }
        let texture = crate::lut::lut_texture(device, "tiled export LUT", size as u32);
        crate::lut::write_lattice(queue, &texture, &stage.lut);
        let view = crate::lut::lut_view(&texture);
        *slot = Some(TiledLut {
            lut: Arc::clone(&stage.lut),
            view: view.clone(),
        });
        self.lut_uploads.fetch_add(1, Ordering::Relaxed);
        Ok(view)
    }

    /// Render `source` with `adjustments` as nonempty, full-width row bands, one
    /// row of `plan`'s tiles per band, top to bottom. Each tile is submitted,
    /// read back and copied before the next, so at most one is in flight and
    /// GPU/staging memory stays bounded by the tile size. `on_tile` runs after
    /// each tile (for progress). Cancellation (checked between and while waiting
    /// on tiles) yields [`Cancelled`]; a tile readback that takes over 60 s fails.
    /// A plan made for other dimensions than `source` yields one error, rather
    /// than bands with uncovered (blank) pixels.
    ///
    /// Polls the device without blocking but waits between polls: call from a
    /// worker thread, never the UI thread.
    #[allow(clippy::too_many_arguments)]
    pub fn render_bands<'a>(
        &'a self,
        device: &'a wgpu::Device,
        queue: &'a wgpu::Queue,
        source: &'a ImageBuffer,
        adjustments: &'a BasicAdjustments,
        plan: &'a TilePlan,
        cancel: &'a AtomicBool,
        mut on_tile: impl FnMut() + 'a,
    ) -> impl Iterator<Item = Result<Vec<[f16; 4]>>> + 'a {
        let mut tiles = plan.tiles().peekable();
        let mut mismatch =
            ((plan.width, plan.height) != (source.width(), source.height())).then(|| {
                anyhow::anyhow!(
                    "Tile plan is for {}x{}, but the source is {}x{}",
                    plan.width,
                    plan.height,
                    source.width(),
                    source.height()
                )
            });
        let mut failed = false;
        let check = move || -> Result<()> {
            ensure!(!cancel.load(Ordering::Relaxed), Cancelled);
            Ok(())
        };
        std::iter::from_fn(move || {
            if let Some(error) = mismatch.take() {
                failed = true;
                return Some(Err(error));
            }
            if failed {
                return None;
            }
            let first = *tiles.peek()?;
            let mut band = || -> Result<Vec<[f16; 4]>> {
                check()?;
                let width = source.width() as usize;
                let count = width
                    .checked_mul(first.height as usize)
                    .context("Export band dimensions overflow")?;
                let mut band = Vec::new();
                band.try_reserve_exact(count)
                    .context("Could not allocate export row band")?;
                band.resize(count, [f16::ZERO; 4]);
                while tiles.peek().is_some_and(|tile| tile.y == first.y) {
                    check()?;
                    let tile = tiles.next().expect("peeked tile");
                    let mut pending =
                        self.submit_adjusted(device, queue, source, tile, adjustments)?;
                    let started = Instant::now();
                    let pixels = loop {
                        check()?;
                        device
                            .poll(wgpu::PollType::Poll)
                            .context("GPU device poll failed")?;
                        if let Some(pixels) = pending.try_read()? {
                            break pixels;
                        }
                        ensure!(
                            started.elapsed() < Duration::from_secs(60),
                            "GPU tile readback timed out"
                        );
                        std::thread::sleep(Duration::from_millis(2));
                    };
                    for (row, pixels) in pixels.chunks_exact(tile.width as usize).enumerate() {
                        let start = row * width + tile.x as usize;
                        band[start..start + pixels.len()].copy_from_slice(pixels);
                    }
                    on_tile();
                    // One tile per submission and at most one in flight; let UI work
                    // enter the shared queue.
                    std::thread::yield_now();
                }
                Ok(band)
            };
            Some(band())
        })
    }
    /// Uploads only this tile, submits one pass and starts map_async. Does not poll or wait.
    /// Keep at most one pending tile per export to bound GPU/staging memory.
    /// Returns an error for non-finite EV or values outside [-5, 5], matching EditState.
    pub fn submit(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &ImageBuffer,
        tile: Tile,
        ev: f32,
    ) -> Result<PendingTile> {
        self.submit_adjusted(
            device,
            queue,
            source,
            tile,
            &BasicAdjustments::exposure(ev)?,
        )
    }
    /// Apply the same validated snapshot as the viewport, without waiting for readback.
    pub fn submit_adjusted(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &ImageBuffer,
        tile: Tile,
        adjustments: &BasicAdjustments,
    ) -> Result<PendingTile> {
        ensure!(
            tile.width > 0
                && tile.height > 0
                && tile
                    .x
                    .checked_add(tile.width)
                    .is_some_and(|x| x <= source.width())
                && tile
                    .y
                    .checked_add(tile.height)
                    .is_some_and(|y| y <= source.height()),
            "Tile lies outside the source image"
        );
        let limits = device.limits();
        let stride = padded_stride(tile.width);
        let size = stride
            .checked_mul(u64::from(tile.height))
            .context("Tile buffer size overflow")?;
        ensure!(
            tile.width.max(tile.height) <= limits.max_texture_dimension_2d
                && size <= limits.max_buffer_size
                && stride <= u64::from(u32::MAX),
            "Tile exceeds granted device limits"
        );
        ensure!(
            tile.width.div_ceil(8) <= limits.max_compute_workgroups_per_dimension
                && tile.height.div_ceil(8) <= limits.max_compute_workgroups_per_dimension,
            "Tile exceeds granted compute dispatch limits"
        );
        let extent = wgpu::Extent3d {
            width: tile.width,
            height: tile.height,
            depth_or_array_layers: 1,
        };
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(tile.width as usize * tile.height as usize)?;
        for y in tile.y..tile.y + tile.height {
            let start = y as usize * source.width() as usize + tile.x as usize;
            pixels.extend_from_slice(&source.pixels()[start..start + tile.width as usize]);
        }
        let mut params = Vec::from(bytemuck::cast_slice(adjustments.uniform_rows()));
        params.extend_from_slice(bytemuck::cast_slice(&[
            tile.x,
            tile.y,
            source.width(),
            source.height(),
        ]));
        let lut_view = self.lut_view(device, queue, adjustments)?;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        // Held through submission so concurrent submits cannot interleave writes
        // to the shared resources. Writes made now apply before this submission
        // and after every earlier one, so reuse never affects earlier tiles.
        let mut resources = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let TileResources { pass, stage } = &mut *resources;
        if pass
            .as_ref()
            .is_none_or(|p| p.extent != extent || p.params_len != params.len())
        {
            *pass = Some(self.pass_resources(device, extent, params.len()));
        }
        let pass = pass.as_ref().expect("created above");
        if stage
            .as_ref()
            .is_none_or(|s| !s.matches(adjustments, &lut_view))
        {
            *stage = Some(self.stage_resources(device, queue, adjustments, lut_view));
        }
        let stage = stage.as_ref().expect("created above");
        queue.write_texture(
            pass.input.as_image_copy(),
            bytemuck::cast_slice(&pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(tile.width * 8),
                rows_per_image: Some(tile.height),
            },
            extent,
        );
        queue.write_buffer(&pass.uniform, 0, &params);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut compute = encoder.begin_compute_pass(&Default::default());
            compute.set_pipeline(&self.pipeline);
            compute.set_bind_group(0, &pass.group, &[]);
            compute.set_bind_group(stages::GROUP, &stage.group, &[]);
            compute.dispatch_workgroups(tile.width.div_ceil(8), tile.height.div_ceil(8), 1);
        }
        encoder.copy_texture_to_buffer(
            pass.output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride as u32),
                    rows_per_image: Some(tile.height),
                },
            },
            extent,
        );
        queue.submit([encoder.finish()]);
        let (tx, ready) = mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        Ok(PendingTile {
            tile,
            buffer,
            ready,
            stride: stride as usize,
        })
    }
}

/// Poll the device with PollType::Poll, then call try_read until ready. No blocking calls.
pub struct PendingTile {
    tile: Tile,
    buffer: wgpu::Buffer,
    ready: Receiver<Result<(), wgpu::BufferAsyncError>>,
    stride: usize,
}
impl PendingTile {
    pub fn try_read(&mut self) -> Result<Option<Vec<[f16; 4]>>> {
        match self.ready.try_recv() {
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                bail!("Tile readback callback disconnected or result already consumed")
            }
            Ok(result) => result.context("GPU tile mapping failed")?,
        }
        let mut pixels = Vec::new();
        if let Err(error) =
            pixels.try_reserve_exact(self.tile.width as usize * self.tile.height as usize)
        {
            // The mapping succeeded, so release it before reporting.
            self.buffer.unmap();
            return Err(error).context("Could not allocate tile pixels");
        }
        let mapped = self.buffer.slice(..).get_mapped_range()?;
        for row in mapped.chunks_exact(self.stride) {
            // Explicit little-endian decoding avoids depending on mapped pointer alignment.
            for pixel in row[..self.tile.width as usize * 8].as_chunks::<8>().0 {
                pixels.push(std::array::from_fn(|c| {
                    f16::from_le_bytes([pixel[c * 2], pixel[c * 2 + 1]])
                }));
            }
        }
        drop(mapped);
        self.buffer.unmap();
        Ok(Some(pixels))
    }
}

#[cfg(test)]
#[path = "../tests/unit/tiled_tests.rs"]
mod tests;
