//! One-tile-per-submit working-space basic adjustments; see [`crate::tile_readback`]
//! for the asynchronous, row-padded readback.
use crate::stages;
use crate::tile::{Tile, TilePlan, region_pixels, write_region};
use crate::tile_readback::{PendingTile, Readback};
use anyhow::{Context, Result, ensure};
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
};
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

/// The LUT texture shared by all tiles of an export, sized exactly N^3.
struct TiledLut {
    lut: Arc<CubeLut>,
    view: wgpu::TextureView,
}
/// What [`PassResources`] are sized for.
#[derive(Clone, Copy, PartialEq)]
struct PassKey {
    extent: wgpu::Extent3d,
    params_len: usize,
}
/// Tile resources reused while the tile size stays the same (every interior
/// tile of an export): textures, the per-tile parameter buffer and their bind group.
struct PassResources {
    key: PassKey,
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
impl PassResources {
    /// Write the tile's source pixels and parameters before its submission.
    fn write(&self, queue: &wgpu::Queue, pixels: &[[f16; 4]], params: &[u8]) {
        write_region(queue, &self.input, pixels);
        queue.write_buffer(&self.uniform, 0, params);
    }
}
#[derive(Default)]
struct TileResources {
    pass: Option<PassResources>,
    stage: Option<StageResources>,
}
/// The per-tile parameters: the adjustment rows, then the tile origin and the
/// source size for position-dependent stages.
fn tile_params(adjustments: &BasicAdjustments, source: &ImageBuffer, tile: Tile) -> Vec<u8> {
    let mut params = Vec::from(bytemuck::cast_slice(adjustments.uniform_rows()));
    params.extend_from_slice(bytemuck::cast_slice(&[
        tile.x,
        tile.y,
        source.width(),
        source.height(),
    ]));
    params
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
    fn pass_resources(&self, device: &wgpu::Device, key: PassKey) -> PassResources {
        let texture = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: key.extent,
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
            size: key.params_len as u64,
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
            key,
            input,
            output,
            uniform,
            group,
        }
    }
    fn stage_resources(
        &self,
        device: &wgpu::Device,
        adjustments: &BasicAdjustments,
        lut_view: wgpu::TextureView,
    ) -> StageResources {
        let finish = adjustments.finish_rows();
        let finish_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tile Finishing params"),
            contents: bytemuck::cast_slice(&finish),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let curves = super::curve_buffer_init(device, "tile tone curves", adjustments);
        let group = stages::bind_group(
            device,
            &self.stage_layout,
            "tile stage bindings",
            stages::Resources {
                curves: &curves,
                lut: &lut_view,
                finish: &finish_buffer,
            },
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
        on_tile: impl FnMut() + 'a,
    ) -> impl Iterator<Item = Result<Vec<[f16; 4]>>> + 'a {
        Bands {
            renderer: self,
            device,
            queue,
            source,
            adjustments,
            cancel,
            on_tile,
            tiles: plan.tiles().peekable(),
            mismatch: plan.check_source(source).err(),
            failed: false,
        }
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
        let readback = Readback::new(device, source, tile)?;
        let pixels = region_pixels(source, tile)?;
        let params = tile_params(adjustments, source, tile);
        let lut_view = self.lut_view(device, queue, adjustments)?;
        // Held through submission so concurrent submits cannot interleave writes
        // to the shared resources. Writes made now apply before this submission
        // and after every earlier one, so reuse never affects earlier tiles.
        let mut resources = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let TileResources { pass, stage } = &mut *resources;
        let key = PassKey {
            extent: tile.extent(),
            params_len: params.len(),
        };
        if pass.as_ref().is_none_or(|p| p.key != key) {
            *pass = Some(self.pass_resources(device, key));
        }
        let pass = pass.as_ref().expect("created above");
        if stage
            .as_ref()
            .is_none_or(|s| !s.matches(adjustments, &lut_view))
        {
            *stage = Some(self.stage_resources(device, adjustments, lut_view));
        }
        let stage = stage.as_ref().expect("created above");
        pass.write(queue, &pixels, &params);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut compute = encoder.begin_compute_pass(&Default::default());
            compute.set_pipeline(&self.pipeline);
            compute.set_bind_group(0, &pass.group, &[]);
            compute.set_bind_group(stages::GROUP, &stage.group, &[]);
            compute.dispatch_workgroups(tile.width.div_ceil(8), tile.height.div_ceil(8), 1);
        }
        readback.copy_from(&mut encoder, &pass.output);
        queue.submit([encoder.finish()]);
        Ok(readback.start_mapping())
    }
}

/// The band iterator of [`TiledRenderer::render_bands`].
struct Bands<'a, F, I: Iterator<Item = Tile>> {
    renderer: &'a TiledRenderer,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    source: &'a ImageBuffer,
    adjustments: &'a BasicAdjustments,
    cancel: &'a AtomicBool,
    on_tile: F,
    tiles: std::iter::Peekable<I>,
    mismatch: Option<anyhow::Error>,
    failed: bool,
}
impl<F: FnMut(), I: Iterator<Item = Tile>> Bands<'_, F, I> {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), Cancelled);
        Ok(())
    }
    /// Render every tile of the band starting at `first`.
    fn band(&mut self, first: Tile) -> Result<Vec<[f16; 4]>> {
        self.check()?;
        let width = self.source.width() as usize;
        let count = width
            .checked_mul(first.height as usize)
            .context("Export band dimensions overflow")?;
        let mut band = Vec::new();
        band.try_reserve_exact(count)
            .context("Could not allocate export row band")?;
        band.resize(count, [f16::ZERO; 4]);
        while let Some(tile) = self.tiles.next_if(|tile| tile.y == first.y) {
            self.check()?;
            let pixels = self.render_tile(tile)?;
            for (row, pixels) in pixels.chunks_exact(tile.width as usize).enumerate() {
                let start = row * width + tile.x as usize;
                band[start..start + pixels.len()].copy_from_slice(pixels);
            }
            (self.on_tile)();
            // One tile per submission and at most one in flight; let UI work
            // enter the shared queue.
            std::thread::yield_now();
        }
        Ok(band)
    }
    /// Submit one tile and poll until its pixels are read back.
    fn render_tile(&self, tile: Tile) -> Result<Vec<[f16; 4]>> {
        let mut pending = self.renderer.submit_adjusted(
            self.device,
            self.queue,
            self.source,
            tile,
            self.adjustments,
        )?;
        let started = Instant::now();
        loop {
            self.check()?;
            self.device
                .poll(wgpu::PollType::Poll)
                .context("GPU device poll failed")?;
            if let Some(pixels) = pending.try_read()? {
                return Ok(pixels);
            }
            ensure!(
                started.elapsed() < Duration::from_secs(60),
                "GPU tile readback timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
impl<F: FnMut(), I: Iterator<Item = Tile>> Iterator for Bands<'_, F, I> {
    type Item = Result<Vec<[f16; 4]>>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.mismatch.take() {
            self.failed = true;
            return Some(Err(error));
        }
        if self.failed {
            return None;
        }
        let first = *self.tiles.peek()?;
        Some(self.band(first))
    }
}
