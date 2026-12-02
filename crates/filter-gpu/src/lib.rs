//! GUI-independent basic pointwise GPU renderer. Uses the caller's device and queue.
use filter_core::{
    ImageBuffer,
    cpu_eval::{BASIC_ROWS, BasicAdjustments},
    curve,
};
use wgpu::util::DeviceExt;

mod histogram;
mod lut;
mod probe;
mod readback;
mod stages;
pub use probe::GpuProbe;
#[cfg(feature = "test-support")]
pub mod testing;
mod tiled;
pub use histogram::GpuHistogram;
pub use lut::LutCache;
pub use tiled::{PendingTile, Tile, TilePlan, TiledRenderer};

/// The device the renderers need: default limits, raised to the adapter's
/// texture size and buffer limits so large images tile less, and no optional
/// features (every texture is `Rgba16Float`, read with `textureLoad`).
pub fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let supported = adapter.limits();
    wgpu::DeviceDescriptor {
        label: Some("shared UI and filter device"),
        required_limits: wgpu::Limits {
            max_texture_dimension_2d: supported.max_texture_dimension_2d,
            max_buffer_size: supported.max_buffer_size,
            max_storage_buffer_binding_size: supported.max_storage_buffer_binding_size,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A `ToneCurves` uniform buffer. Its contents are only read while the
/// adjustment parameters flag active curves, so it may start zeroed.
fn curve_buffer(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: curve::UNIFORM_BYTES as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
/// Write active curve tables before a submission that uses `adjustments`.
fn write_curves(queue: &wgpu::Queue, buffer: &wgpu::Buffer, adjustments: &BasicAdjustments) {
    if let Some(curves) = adjustments.curves() {
        queue.write_buffer(buffer, 0, bytemuck::cast_slice(curves.uniform_rows()));
    }
}
/// A long-lived `ToneCurves` buffer that skips re-uploading the 16 KiB tables
/// when they are unchanged: the same snapshot (every repaint) or equal tables
/// (edits that leave the curves alone).
struct CurveBuffer {
    buffer: wgpu::Buffer,
    uploaded: std::sync::Mutex<Option<std::sync::Arc<curve::CurveLut>>>,
    uploads: std::sync::atomic::AtomicU64,
}
impl CurveBuffer {
    fn new(device: &wgpu::Device, label: &str) -> Self {
        Self {
            buffer: curve_buffer(device, label),
            uploaded: std::sync::Mutex::new(None),
            uploads: std::sync::atomic::AtomicU64::new(0),
        }
    }
    /// Write active curve tables before a submission that uses `adjustments`.
    /// Identity curves need no write: the stage is flagged off.
    fn write(&self, queue: &wgpu::Queue, adjustments: &BasicAdjustments) {
        let Some(curves) = adjustments.curves() else {
            return;
        };
        let mut uploaded = self
            .uploaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if uploaded
            .as_ref()
            .is_some_and(|old| std::sync::Arc::ptr_eq(old, curves) || **old == **curves)
        {
            return;
        }
        queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(curves.uniform_rows()));
        // Holding the Arc keeps ptr_eq safe against address reuse.
        *uploaded = Some(std::sync::Arc::clone(curves));
        self.uploads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
/// Devices must bind the 16 KiB curve tables as a uniform.
fn ensure_curve_limits(device: &wgpu::Device) -> anyhow::Result<()> {
    anyhow::ensure!(
        device.limits().max_uniform_buffer_binding_size >= curve::UNIFORM_BYTES as u64,
        "Device uniform limits cannot hold tone curve tables"
    );
    Ok(())
}

/// WGSL of the shared pointwise stages (`apply_basic` and the output helpers).
/// A shader that appends an entry point must bind the shared stage resources
/// (curve tables, LUT texture, Finishing params) at `@group(1)` as declared at
/// the top, and keep its own resources in `@group(0)`.
pub const PIPELINE_WGSL: &str = concat!(
    include_str!("stages.wgsl"),
    "\n",
    include_str!("working.wgsl"),
    "\n",
    include_str!("lut.wgsl"),
    "\n",
    include_str!("vignette.wgsl"),
    "\n",
    include_str!("output.wgsl"),
    "\n",
);

fn pipeline_shader(device: &wgpu::Device, body: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("pipeline shader"),
        source: wgpu::ShaderSource::Wgsl(format!("{PIPELINE_WGSL}{body}").into()),
    })
}

/// Draws the full pointwise pipeline (basic adjustments, curves, color, LUT and
/// vignette) into a viewport render pass on the caller's device.
pub struct ViewportRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    target_is_srgb: bool,
    viewport: wgpu::Buffer,
    curves: CurveBuffer,
    finishing: lut::FinishingGpu,
    /// The shared stage group over `curves` and `finishing`, bound for every frame.
    stages: wgpu::BindGroup,
}
pub struct SourceTexture {
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    placement: Placement,
}
/// Where an uploaded texture sits in its whole source image, for
/// position-dependent stages (the vignette): the texture's origin and extent in
/// normalized source coordinates, and the full source size in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    origin: [f64; 2],
    extent: [f64; 2],
    frame: [f32; 2],
}
impl SourceTexture {
    /// Declare that this texture is a reduced copy (proxy) of a whole source of
    /// `width` x `height` pixels, so position-dependent stages use the source
    /// aspect. Textures from `upload_region` already know their source.
    ///
    /// # Panics
    /// Panics if either dimension is zero.
    #[must_use]
    pub fn with_source_size(mut self, width: u32, height: u32) -> Self {
        assert!(width > 0 && height > 0, "source size must be positive");
        self.placement = Placement {
            origin: [0.0; 2],
            extent: [1.0; 2],
            frame: [width as f32, height as f32],
        };
        self
    }
}
#[derive(Clone)]
pub struct ViewportFrame {
    pub bind_group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    placement: Placement,
}
/// Rows of the viewport `Params` uniform: basic rows, output flags, texture UV
/// rect, viewport rect, source placement and source size.
type FrameRows = [[f32; 4]; BASIC_ROWS + 5];

/// Reusable staging memory for a viewport's many small uniform updates.
/// Flush after updating all frames and before submitting their paint pass.
pub struct FrameUpdates {
    device: wgpu::Device,
    queue: wgpu::Queue,
    staging: wgpu::util::StagingBelt,
    encoder: Option<wgpu::CommandEncoder>,
}
impl FrameUpdates {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            staging: wgpu::util::StagingBelt::new(device.clone(), 16 * 1024),
            encoder: None,
        }
    }
    fn write(&mut self, target: &wgpu::Buffer, params: &FrameRows) {
        let encoder = self.encoder.get_or_insert_with(|| {
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("viewport uniform updates"),
                })
        });
        let bytes = bytemuck::cast_slice(params);
        self.staging
            .write_buffer(
                encoder,
                target,
                0,
                wgpu::BufferSize::new(bytes.len() as u64).unwrap(),
            )
            .copy_from_slice(bytes);
    }
    /// Submit all staged updates together, then recycle staging chunks through
    /// asynchronous mapping. The caller's regular nonblocking poll drives reuse.
    pub fn flush(&mut self) {
        if let Some(encoder) = self.encoder.take() {
            self.staging.finish();
            self.queue.submit([encoder.finish()]);
            self.staging.recall();
        }
    }
}
impl ViewportRenderer {
    /// Fails if the device limits cannot hold the tone curve tables or the
    /// fixed 65^3 LUT texture.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> anyhow::Result<Self> {
        ensure_curve_limits(device)?;
        let finishing =
            lut::FinishingGpu::new(device, "viewport Finishing params", LutCache::new(device)?);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("viewport bindings"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        // Read with textureLoad only; no sampler filters it.
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let stage_layout = stages::layout(device);
        let shader = pipeline_shader(device, include_str!("viewport.wgsl"));
        let pipeline_layout =
            stages::pipeline_layout(device, "viewport layout", &layout, &stage_layout);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("viewport pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        // Physical bounds, then the before/after split (0: edited everywhere).
        let viewport = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("viewport physical bounds and compare split"),
            contents: bytemuck::cast_slice(&[0.0_f32, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let curves = CurveBuffer::new(device, "viewport tone curves");
        let stages = stages::bind_group(
            device,
            &stage_layout,
            "viewport stage bindings",
            &curves.buffer,
            finishing.view(),
            finishing.params(),
        );
        Ok(Self {
            pipeline,
            layout,
            target_is_srgb: format.is_srgb(),
            viewport,
            curves,
            finishing,
            stages,
        })
    }
    /// Set physical viewport origin/size before painting. All frames from this
    /// renderer share these bounds; use one renderer per simultaneous viewport.
    pub fn set_viewport(&self, queue: &wgpu::Queue, bounds: [f32; 4]) {
        assert!(bounds.iter().all(|v| v.is_finite()) && bounds[2] > 0.0 && bounds[3] > 0.0);
        queue.write_buffer(&self.viewport, 0, bytemuck::cast_slice(&bounds));
    }
    /// Before/after comparison for all frames of this renderer: fragments whose
    /// physical framebuffer x lies left of `x` show the unedited source, without
    /// basic adjustments. `0.0` (the default) shows the edit everywhere; a value
    /// beyond the target's right edge, such as `f32::MAX`, shows only the original.
    ///
    /// # Panics
    /// Panics if `x` is not finite.
    pub fn set_before_until(&self, queue: &wgpu::Queue, x: f32) {
        assert!(x.is_finite(), "compare split must be finite");
        queue.write_buffer(&self.viewport, 16, bytemuck::bytes_of(&x));
    }
    /// Viewport-only clipping overlay for all frames of this renderer: pure blue
    /// where any output channel is at or below the black endpoint (`shadows`) and
    /// pure red where any is at or above white (`highlights`; it wins when both
    /// hold). The tests match the histogram's any-channel clipping summary, on the
    /// unclipped linear-sRGB output of whatever each fragment shows, so the
    /// before side of a comparison is flagged too. Transparent fragments and
    /// nonfinite output are not flagged. Both default to off, which leaves the
    /// output unchanged.
    pub fn set_clipping_overlay(&self, queue: &wgpu::Queue, shadows: bool, highlights: bool) {
        queue.write_buffer(
            &self.viewport,
            20,
            bytemuck::cast_slice(&[
                f32::from(u8::from(shadows)),
                f32::from(u8::from(highlights)),
            ]),
        );
    }
    /// Shared stage data for all frames of this renderer, like
    /// [`Self::set_viewport`]: the tone curve tables, the Finishing params (LUT
    /// and vignette) and the LUT lattice. Call before painting whenever the
    /// adjustments may have changed; frame creation and [`Self::update_frame`]
    /// write only per-frame rows. The lattice uploads only when it changed.
    /// Never blocks. An error (a lattice beyond the device 3D texture limit)
    /// leaves the LUT stage off; the other stages are still written.
    pub fn set_adjustments(
        &self,
        queue: &wgpu::Queue,
        adjustments: &BasicAdjustments,
    ) -> anyhow::Result<()> {
        self.curves.write(queue, adjustments);
        self.finishing.set(queue, adjustments)
    }
    /// Lattice uploads performed so far (diagnostics and tests).
    pub fn lut_uploads(&self) -> u64 {
        self.finishing.uploads()
    }
    /// Tone curve table uploads performed so far (diagnostics and tests).
    pub fn curve_uploads(&self) -> u64 {
        self.curves
            .uploads
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    /// This renderer's LUT texture, to share with a [`GpuHistogram`] or
    /// [`GpuProbe`] on the same device so a LUT uploads once.
    pub fn lut_cache(&self) -> LutCache {
        self.finishing.cache().clone()
    }
    /// Upload a whole image; see [`Self::upload_region`].
    pub fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: &ImageBuffer,
    ) -> anyhow::Result<SourceTexture> {
        self.upload_region(
            device,
            queue,
            image,
            Tile {
                x: 0,
                y: 0,
                width: image.width(),
                height: image.height(),
            },
        )
    }
    /// Upload a bounded source region, premultiplying before bilinear sampling.
    /// Callers can include a one-pixel border for seamless adjacent tiles.
    pub fn upload_region(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: &ImageBuffer,
        region: Tile,
    ) -> anyhow::Result<SourceTexture> {
        anyhow::ensure!(
            region.width > 0
                && region.height > 0
                && region
                    .x
                    .checked_add(region.width)
                    .is_some_and(|x| x <= image.width())
                && region
                    .y
                    .checked_add(region.height)
                    .is_some_and(|y| y <= image.height()),
            "Viewport region lies outside the source image"
        );
        anyhow::ensure!(
            region.width.max(region.height) <= device.limits().max_texture_dimension_2d,
            "Viewport region exceeds granted texture limits"
        );
        let mut data = Vec::new();
        data.try_reserve_exact(region.width as usize * region.height as usize)?;
        for y in region.y..region.y + region.height {
            let start = y as usize * image.width() as usize + region.x as usize;
            data.extend(
                image.pixels()[start..start + region.width as usize]
                    .iter()
                    .map(|p| {
                        let a = p[3].to_f32();
                        [
                            half::f16::from_f32(p[0].to_f32() * a),
                            half::f16::from_f32(p[1].to_f32() * a),
                            half::f16::from_f32(p[2].to_f32() * a),
                            p[3],
                        ]
                    }),
            );
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("linear Rec.2020 viewport source"),
            size: wgpu::Extent3d {
                width: region.width,
                height: region.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&data),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(region.width * 8),
                rows_per_image: Some(region.height),
            },
            texture.size(),
        );
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        Ok(SourceTexture {
            view: texture.create_view(&Default::default()),
            width: region.width,
            height: region.height,
            placement: Placement {
                origin: [f64::from(region.x) / w, f64::from(region.y) / h],
                extent: [f64::from(region.width) / w, f64::from(region.height) / h],
                frame: [image.width() as f32, image.height() as f32],
            },
        })
    }
    /// Render a validated basic-adjustment snapshot over a UV region.
    pub fn frame_region_adjusted(
        &self,
        device: &wgpu::Device,
        source: &SourceTexture,
        adjustments: &BasicAdjustments,
        uv: [f32; 4],
    ) -> ViewportFrame {
        self.frame_region_placed(device, source, adjustments, uv, [0.0, 0.0, 1.0, 1.0])
    }
    /// Draw into a normalized subrectangle of the viewport (top-left origin).
    /// UVs refer to the uploaded texture, including any filtering border.
    pub fn frame_region_placed(
        &self,
        device: &wgpu::Device,
        source: &SourceTexture,
        adjustments: &BasicAdjustments,
        uv: [f32; 4],
        rect: [f32; 4],
    ) -> ViewportFrame {
        let params = self.frame_params(source.placement, adjustments, uv, rect);
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("viewport frame parameters"),
            contents: bytemuck::cast_slice(&params),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewport frame"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.viewport.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        ViewportFrame {
            bind_group,
            uniform,
            placement: source.placement,
        }
    }
    /// Stage an update to a reusable frame; flush updates before painting it.
    /// Clones share GPU resources and receive these updates too. Use separate frames
    /// for separate draws in a submission, rather than updating one frame per draw.
    pub fn update_frame(
        &self,
        updates: &mut FrameUpdates,
        frame: &ViewportFrame,
        adjustments: &BasicAdjustments,
        uv: [f32; 4],
        rect: [f32; 4],
    ) {
        updates.write(
            &frame.uniform,
            &self.frame_params(frame.placement, adjustments, uv, rect),
        );
    }
    fn frame_params(
        &self,
        placement: Placement,
        adjustments: &BasicAdjustments,
        uv: [f32; 4],
        rect: [f32; 4],
    ) -> FrameRows {
        let mut params = [[0.0; 4]; BASIC_ROWS + 5];
        params[..BASIC_ROWS].copy_from_slice(adjustments.uniform_rows());
        params[BASIC_ROWS][0] = if self.target_is_srgb { 1.0 } else { 0.0 };
        params[BASIC_ROWS + 1] = uv;
        params[BASIC_ROWS + 2] = rect;
        params[BASIC_ROWS + 3] = source_place(placement, uv, rect);
        params[BASIC_ROWS + 4] = [placement.frame[0], placement.frame[1], 0.0, 0.0];
        params
    }
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'_>, frame: &ViewportFrame) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &frame.bind_group, &[]);
        pass.set_bind_group(stages::GROUP, &self.stages, &[]);
        pass.draw(0..6, 0..1);
    }
}
/// Affine map from viewport UV to normalized source coordinates (scale xy, offset
/// zw), folded in f64 from the same chain the fragment shader samples through:
/// `texture_uv = uv.xy + (viewport_uv - rect.xy) / rect.zw * uv.zw`, then
/// `source_uv = origin + texture_uv * extent`. `rect` is a normalized viewport
/// rect; callers only place frames with a positive size.
fn source_place(placement: Placement, uv: [f32; 4], rect: [f32; 4]) -> [f32; 4] {
    debug_assert!(rect[2] > 0.0 && rect[3] > 0.0, "empty frame rect {rect:?}");
    let [u, r] = [uv, rect].map(|v| v.map(f64::from));
    std::array::from_fn::<f32, 4, _>(|i| {
        let c = i % 2;
        let scale = u[2 + c] / r[2 + c] * placement.extent[c];
        if i < 2 {
            scale as f32
        } else {
            (placement.origin[c] + u[c] * placement.extent[c] - r[c] * scale) as f32
        }
    })
}
