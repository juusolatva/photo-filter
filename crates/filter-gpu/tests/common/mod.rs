//! Shared software-adapter helpers for the LUT GPU tests.
#![allow(dead_code)]
use filter_core::{
    ImageBuffer,
    cpu_eval::BasicAdjustments,
    edit::EditState,
    lut::{CubeLut, LutDomain, LutHeader, LutSlot},
};
use filter_gpu::{TilePlan, TiledRenderer};
use half::f16;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use wgpu::util::DeviceExt;

pub fn gpu() -> (wgpu::Device, wgpu::Queue) {
    filter_gpu::testing::software_device()
}

/// Domain `[lo, hi]` on every channel.
pub type Domain = ([f32; 3], [f32; 3]);
pub const UNIT: Domain = ([0.0; 3], [1.0; 3]);
pub const SHIFTED: Domain = ([-0.2, -0.1, 0.0], [1.5, 1.2, 0.9]);

/// A film-like lattice with slope below 3 and cross-channel terms. Its offsets avoid
/// placing a flat plateau exactly on a histogram bin edge, where one ulp changes the bin.
/// Values are
/// absolute encoded sRGB; node coordinates are mapped through the domain.
pub fn film_lut(n: usize, (lo, hi): Domain) -> CubeLut {
    let mut texels = Vec::with_capacity(3 * n * n * n);
    let s = (n - 1) as f32;
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let c = [r, g, b].map(|v| v as f32 / s);
                let x = std::array::from_fn::<f32, 3, _>(|k| lo[k] + c[k] * (hi[k] - lo[k]));
                let out = [
                    0.9 * x[0].clamp(0.0, 1.0).powf(1.15) + 0.08 * x[1] + 0.037,
                    0.05 + 0.85 * x[1] + 0.12 * (x[2] - x[0]),
                    0.1 + 0.7 * x[2] + 0.2 * x[0] * x[1],
                ];
                texels.extend(out.map(|v| f16::from_f32(v).to_bits()));
            }
        }
    }
    CubeLut::new(
        LutHeader {
            size: n,
            title: "film",
            domain: LutDomain { min: lo, max: hi },
        },
        texels,
    )
    .unwrap()
}
pub fn lut_edit(lut: &Arc<CubeLut>, strength: f32) -> EditState {
    let mut edit = EditState::default();
    edit.finishing.lut = LutSlot::Cube(Arc::clone(lut));
    edit.finishing.lut_strength = strength;
    edit
}
pub fn adjustments(lut: &Arc<CubeLut>, strength: f32) -> BasicAdjustments {
    BasicAdjustments::new(&lut_edit(lut, strength)).unwrap()
}
/// Tone and color edits stacked below a LUT.
pub fn graded(lut: &Arc<CubeLut>, strength: f32) -> BasicAdjustments {
    let mut edit = lut_edit(lut, strength);
    edit.calibration.exposure = 0.3;
    edit.tone.contrast = 0.4;
    edit.color.scalars.saturation = 0.2;
    edit.curves.master.0 = vec![[0.0, 0.03], [0.5, 0.55], [1.0, 0.97]];
    BasicAdjustments::new(&edit).unwrap()
}

/// Gradients, HDR, negative and alpha-bearing pixels; no non-finite values.
pub fn pixels(w: u32, h: u32) -> Vec<[f32; 4]> {
    (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / (w - 1) as f32;
            let rgb = match i / w % 5 {
                0 => [x * x, x, 1.0 - x],
                1 => [x * 4.0 - 1.0, x * 2.0 - 0.5, 0.125],
                2 => [x * 0.001; 3],
                3 => [0.18, x * 1.6, 0.5 - x],
                _ => [x, 1.0 - x, x * x * 2.0],
            };
            let a = [0.0, 0.25, 0.5, 1.0][i as usize % 4];
            [rgb[0], rgb[1], rgb[2], a].map(|v| f16::from_f32(v).to_f32())
        })
        .collect()
}
pub fn image(w: u32, h: u32) -> ImageBuffer {
    ImageBuffer::new(
        w,
        h,
        pixels(w, h)
            .into_iter()
            .map(|p| p.map(f16::from_f32))
            .collect(),
    )
    .unwrap()
}
pub fn special_pixels() -> Vec<[f32; 4]> {
    vec![
        [f32::NAN, 0.5, 0.5, 1.0],
        [0.2, f32::INFINITY, 0.5, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 0.5],
        [-0.3, 0.2, 0.05, 1.0],
        [4.0, 0.1, -0.2, 1.0],
        [0.0; 4],
    ]
}

/// Stage-by-stage tolerances of the existing f32 and f16 tile comparisons.
pub fn compare(expected: [f32; 4], actual: [f32; 4], what: &str) {
    for c in 0..3 {
        if !expected[c].is_finite() {
            assert_eq!(
                actual[c].to_bits() & 0x7f80_0000,
                0x7f80_0000,
                "{what}: {actual:?} != {expected:?}"
            );
            continue;
        }
        assert!(
            actual[c].is_finite()
                && (actual[c] - expected[c]).abs() <= 2e-5 * (1.0 + expected[c].abs()),
            "{what}: {actual:?} != {expected:?}"
        );
    }
    assert_eq!(actual[3].to_bits(), expected[3].to_bits(), "{what}");
    if expected[..3].iter().all(|v| v.is_finite()) {
        compare_display(expected, actual, what);
    }
}
fn compare_display(expected: [f32; 4], actual: [f32; 4], what: &str) {
    let a = filter_core::color::rec2020_to_linear_srgb(actual[..3].try_into().unwrap());
    let b = filter_core::color::rec2020_to_linear_srgb(expected[..3].try_into().unwrap());
    for c in 0..3 {
        let encoded =
            |x: f32| (filter_core::color::linear_to_srgb(x).clamp(0.0, 1.0) * 255.0).round();
        assert!(
            (encoded(a[c]) - encoded(b[c])).abs() < 2.0,
            "display {what}: {a:?} != {b:?}"
        );
    }
}
/// f16 tile output: the f16-rounded reference plus one f16 step and the f32 tolerance.
pub fn compare_stored(expected: [f32; 4], actual: [f32; 4], what: &str) {
    for c in 0..3 {
        let stored = f16::from_f32(expected[c]);
        if !expected[c].is_finite() {
            assert!(!actual[c].is_finite(), "{what}: {actual:?} {expected:?}");
            continue;
        }
        let step = (f16::from_bits(stored.to_bits() + 1).to_f32() - stored.to_f32()).abs();
        let bound = step + 2e-5 * (1.0 + expected[c].abs());
        assert!(
            actual[c].is_finite() && (actual[c] - stored.to_f32()).abs() <= bound,
            "stored {what}, channel {c}: {actual:?} != {expected:?} (bound {bound})"
        );
    }
    assert_eq!(actual[3], expected[3], "{what}");
}

/// Compute harness running `apply_basic` over f32 pixels with the LUT bound
/// exactly as the renderers bind it (texture of the LUT's size, 80-byte FinishParams).
pub struct Runner<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
}
impl<'a> Runner<'a> {
    pub fn new(device: &'a wgpu::Device, queue: &'a wgpu::Queue) -> Self {
        let code = format!(
            "{}{}",
            filter_gpu::PIPELINE_WGSL,
            r#"
            @group(0) @binding(0) var<storage, read> input: array<vec4<f32>>;
            @group(0) @binding(1) var<storage, read_write> output: array<vec4<f32>>;
            @group(0) @binding(2) var<uniform> params: BasicParams;
            // Per pixel: normalized source uv (xy) and source size in pixels (zw).
            @group(0) @binding(3) var<storage, read> positions: array<vec4<f32>>;
            @compute @workgroup_size(64)
            fn main(@builtin(global_invocation_id) id:vec3<u32>) {
                if id.x < arrayLength(&input) {
                    let p = positions[id.x];
                    output[id.x]=apply_basic(input[id.x],params,p.xy,p.zw);
                }
            }
        "#
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(code.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        Self {
            device,
            queue,
            pipeline,
        }
    }
    /// Every pixel at the centre of a 1x1 source; only valid without a vignette.
    pub fn run(&self, input: &[[f32; 4]], settings: &BasicAdjustments) -> Vec<[f32; 4]> {
        let positions = vec![[0.5, 0.5, 1.0, 1.0]; input.len()];
        self.run_at(input, &positions, settings)
    }
    /// `positions[i]` is pixel i's normalized source uv and the source size in
    /// pixels, `[u, v, width, height]`, as passed to `BasicAdjustments::pixel_at`.
    pub fn run_at(
        &self,
        input: &[[f32; 4]],
        positions: &[[f32; 4]],
        settings: &BasicAdjustments,
    ) -> Vec<[f32; 4]> {
        assert_eq!(input.len(), positions.len());
        let size = (input.len() * 16) as u64;
        let source = self.buffer(bytemuck::cast_slice(input), wgpu::BufferUsages::STORAGE);
        let positions = self.buffer(bytemuck::cast_slice(positions), wgpu::BufferUsages::STORAGE);
        let output = self.empty(
            size,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let readback = self.empty(
            size,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let params = self.buffer(
            bytemuck::cast_slice(settings.uniform_rows()),
            wgpu::BufferUsages::UNIFORM,
        );
        let bindings = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                entry(0, source.as_entire_binding()),
                entry(1, output.as_entire_binding()),
                entry(2, params.as_entire_binding()),
                entry(3, positions.as_entire_binding()),
            ],
        });
        let stage_bindings = self.stage_bindings(settings);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bindings, &[]);
            pass.set_bind_group(1, &stage_bindings, &[]);
            pass.dispatch_workgroups((input.len() as u32).div_ceil(64), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
        self.queue.submit([encoder.finish()]);
        read_floats(self.device, &readback)
    }
    fn buffer(&self, contents: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents,
                usage,
            })
    }
    fn empty(&self, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    }
    /// Curve tables, the exact LUT texture and the Finishing params of `settings`.
    fn stage_bindings(&self, settings: &BasicAdjustments) -> wgpu::BindGroup {
        let tables = settings.curves().map_or_else(
            || vec![0; filter_core::curve::UNIFORM_BYTES],
            |lut| bytemuck::cast_slice(lut.uniform_rows()).to_vec(),
        );
        let curves = self.buffer(&tables, wgpu::BufferUsages::UNIFORM);
        let lut_params = self.buffer(
            bytemuck::cast_slice(&settings.finish_rows()),
            wgpu::BufferUsages::UNIFORM,
        );
        let lut_view = exact_lut_view(self.device, self.queue, settings);
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(1),
            entries: &[
                entry(0, curves.as_entire_binding()),
                entry(1, wgpu::BindingResource::TextureView(&lut_view)),
                entry(2, lut_params.as_entire_binding()),
            ],
        })
    }
}
/// Wait for the submitted copy into `readback` and return its f32 pixels.
fn read_floats(device: &wgpu::Device, readback: &wgpu::Buffer) -> Vec<[f32; 4]> {
    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        tx.send(r).unwrap();
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(30)),
        })
        .unwrap();
    rx.recv().unwrap().unwrap();
    let mapped = readback.slice(..).get_mapped_range().unwrap();
    let result = bytemuck::cast_slice::<u8, [f32; 4]>(&mapped).to_vec();
    drop(mapped);
    readback.unmap();
    result
}
fn entry(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}
/// A texture of exactly the active LUT's size (1^3 when inactive).
fn exact_lut_view(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    settings: &BasicAdjustments,
) -> wgpu::TextureView {
    let n = settings.lut().map_or(1, |stage| stage.lut.size() as u32);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: n,
            height: n,
            depth_or_array_layers: n,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    if let Some(stage) = settings.lut() {
        let rgba: Vec<u16> = stage
            .lut
            .texels()
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], f16::ONE.to_bits()])
            .collect();
        queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&rgba),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8 * n),
                rows_per_image: Some(n),
            },
            texture.size(),
        );
    }
    texture.create_view(&Default::default())
}

pub fn read_tile(device: &wgpu::Device, pending: &mut filter_gpu::PendingTile) -> Vec<[f16; 4]> {
    let started = Instant::now();
    loop {
        device.poll(wgpu::PollType::Poll).unwrap();
        if let Some(pixels) = pending.try_read().unwrap() {
            return pixels;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "tile timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
/// Renders whole images tile by tile with one `TiledRenderer`.
pub struct Tiles<'a> {
    pub renderer: &'a TiledRenderer,
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
}
impl Tiles<'_> {
    /// Render every tile of an `edge` plan and assemble the image.
    pub fn render(
        &self,
        image: &ImageBuffer,
        edge: u32,
        settings: &BasicAdjustments,
    ) -> Vec<[f16; 4]> {
        let Self {
            renderer,
            device,
            queue,
        } = *self;
        let (w, h) = (image.width() as usize, image.height() as usize);
        let plan = TilePlan::new(image.width(), image.height(), &device.limits(), edge).unwrap();
        let mut out = vec![[f16::ZERO; 4]; w * h];
        for tile in plan.tiles() {
            let mut pending = renderer
                .submit_adjusted(device, queue, image, tile, settings)
                .unwrap();
            let data = read_tile(device, &mut pending);
            for (row, data) in data.chunks_exact(tile.width as usize).enumerate() {
                let start = (tile.y as usize + row) * w + tile.x as usize;
                out[start..start + data.len()].copy_from_slice(data);
            }
        }
        out
    }
}

/// Paints viewport frames into an Rgba8Unorm target cleared to black and
/// reads the target back.
pub struct Painter<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub renderer: &'a filter_gpu::ViewportRenderer,
}
impl Painter<'_> {
    /// Paint `frames` (each with its own placement rect) into a w x h target;
    /// returns tightly packed RGBA rows.
    pub fn paint(&self, frames: &[filter_gpu::ViewportFrame], (w, h): (u32, u32)) -> Vec<u8> {
        let output = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let stride = (w * 4).next_multiple_of(256);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.encode(&output, frames);
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(h),
                },
            },
            output.size(),
        );
        self.queue.submit([encoder.finish()]);
        read_rows(self.device, &staging, stride, w * 4)
    }
    /// An encoder that clears `output` and paints `frames` into it.
    fn encode(
        &self,
        output: &wgpu::Texture,
        frames: &[filter_gpu::ViewportFrame],
    ) -> wgpu::CommandEncoder {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let view = output.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        for frame in frames {
            self.renderer.paint(&mut pass, frame);
        }
        drop(pass);
        encoder
    }
}

/// Wait for the submitted copy into `staging`, then return the first
/// `row_bytes` of every `stride`-byte row.
fn read_rows(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    stride: u32,
    row_bytes: u32,
) -> Vec<u8> {
    let (tx, rx) = std::sync::mpsc::channel();
    staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        tx.send(r).unwrap();
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(30)),
        })
        .unwrap();
    rx.recv().unwrap().unwrap();
    let mapped = staging.slice(..).get_mapped_range().unwrap();
    let out = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..row_bytes as usize].iter().copied())
        .collect();
    drop(mapped);
    staging.unmap();
    out
}
