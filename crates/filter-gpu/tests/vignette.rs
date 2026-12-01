//! Software-adapter parity for the Finishing vignette: cargo test -p filter-gpu --test vignette -- --ignored
mod common;
use common::*;
use filter_core::{
    ImageBuffer,
    cpu_eval::{BasicAdjustments, pixel_uv},
    edit::EditState,
    histogram::Histogram,
    probe::ProbeSample,
};
use filter_gpu::{ExposureRenderer, GpuHistogram, GpuProbe, TiledExposure};
use half::f16;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn vignette_edit(amount: f32, midpoint: f32, roundness: f32, feather: f32) -> EditState {
    let mut edit = EditState::default();
    edit.finishing.vignette_amount = amount;
    edit.finishing.vignette_midpoint = midpoint;
    edit.finishing.vignette_roundness = roundness;
    edit.finishing.vignette_feather = feather;
    edit
}
fn vignette(amount: f32, midpoint: f32, roundness: f32, feather: f32) -> BasicAdjustments {
    BasicAdjustments::new(&vignette_edit(amount, midpoint, roundness, feather)).unwrap()
}
/// A LUT, grading and curves stacked below a vignette.
fn stacked(lut: &Arc<filter_core::lut::CubeLut>) -> BasicAdjustments {
    let mut edit = vignette_edit(-0.6, 0.3, 0.5, 0.7);
    edit.finishing.lut = filter_core::lut::LutSlot::Cube(Arc::clone(lut));
    edit.finishing.lut_strength = 0.8;
    edit.calibration.exposure = 0.3;
    edit.tone.contrast = 0.4;
    edit.color.scalars.saturation = 0.2;
    edit.curves.master.0 = vec![[0.0, 0.03], [0.5, 0.55], [1.0, 0.97]];
    BasicAdjustments::new(&edit).unwrap()
}
/// The vignette settings under test: the full amount x midpoint x roundness x feather
/// matrix, plus the stacked LUT/grading case.
fn matrix() -> Vec<(String, BasicAdjustments)> {
    let mut cases = Vec::new();
    for amount in [-1.0, -0.4, 0.6, 1.0] {
        for midpoint in [0.0, 0.5, 1.0] {
            for roundness in [-1.0, 0.0, 1.0] {
                for feather in [0.0, 0.5, 1.0] {
                    cases.push((
                        format!("a={amount} m={midpoint} r={roundness} f={feather}"),
                        vignette(amount, midpoint, roundness, feather),
                    ));
                }
            }
        }
    }
    cases.push(("stacked".into(), stacked(&Arc::new(film_lut(17, SHIFTED)))));
    cases
}
fn frame_of(image: &ImageBuffer) -> [f32; 2] {
    [image.width() as f32, image.height() as f32]
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn f32_shader_matches_cpu_over_the_control_matrix_on_a_non_square_frame() {
    let (device, queue) = gpu();
    let runner = Runner::new(&device);
    let (w, h) = (37u32, 23u32);
    let frame = [w as f32, h as f32];
    let mut input = pixels(w, h);
    let mut positions: Vec<[f32; 4]> = (0..w * h)
        .map(|i| {
            let uv = pixel_uv(i % w, i / w, frame);
            [uv[0], uv[1], frame[0], frame[1]]
        })
        .collect();
    // Non-finite and out-of-range pixels at assorted positions.
    for (i, p) in special_pixels().into_iter().enumerate() {
        let uv = pixel_uv(i as u32 * 7 % w, i as u32 * 5 % h, frame);
        input.push(p);
        positions.push([uv[0], uv[1], frame[0], frame[1]]);
    }
    let neutral = runner.run_at(
        &device,
        &queue,
        &input,
        &positions,
        &BasicAdjustments::default(),
    );
    for (name, settings) in matrix() {
        assert!(settings.vignette().is_some(), "{name}");
        let actual = runner.run_at(&device, &queue, &input, &positions, &settings);
        for ((p, q), pos) in input.iter().zip(&actual).zip(&positions) {
            compare(settings.pixel_at(*p, [pos[0], pos[1]], frame), *q, &name);
        }
        if !name.contains("stacked") {
            assert!(
                neutral.iter().zip(&actual).any(|(a, b)| a != b),
                "{name}: the vignette changed nothing"
            );
        }
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn half_float_tiles_match_cpu_and_are_identical_across_tile_sizes() {
    let (device, queue) = gpu();
    let image = image(67, 23);
    let frame = frame_of(&image);
    let width = image.width();
    let renderer = TiledExposure::new(&device);
    let lut = Arc::new(film_lut(17, UNIT));
    let cases: Vec<(String, BasicAdjustments)> = vec![
        ("dark".into(), vignette(-0.8, 0.2, 0.0, 0.6)),
        ("bright circle".into(), vignette(0.9, 0.5, 1.0, 0.3)),
        ("square".into(), vignette(-1.0, 0.0, -1.0, 1.0)),
        ("stacked".into(), stacked(&lut)),
    ];
    for (name, settings) in cases {
        let mut reference: Option<Vec<[f16; 4]>> = None;
        for edge in [67, 32, 17, 13, 5] {
            let actual = render_tiles(&renderer, &device, &queue, &image, edge, &settings);
            for (i, (p, q)) in image.pixels().iter().zip(&actual).enumerate() {
                let uv = pixel_uv(i as u32 % width, i as u32 / width, frame);
                let expected = settings.pixel_at(p.map(f16::to_f32), uv, frame);
                compare_stored(expected, q.map(f16::to_f32), &format!("{name} edge {edge}"));
            }
            match &reference {
                Some(reference) => assert_eq!(&actual, reference, "tile seam {name} edge {edge}"),
                None => reference = Some(actual),
            }
        }
        assert_ne!(
            reference.unwrap(),
            image.pixels(),
            "{name}: the vignette changed nothing"
        );
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn inactive_vignette_is_bit_exact_with_default_on_tiles_and_f32() {
    let (device, queue) = gpu();
    let image = image(41, 19);
    // Amount 0 disables the stage whatever the other controls say.
    let off = vignette(0.0, 0.9, -1.0, 0.1);
    assert!(off.vignette().is_none());
    let renderer = TiledExposure::new(&device);
    let tiled_off = render_tiles(&renderer, &device, &queue, &image, 13, &off);
    let tiled_default = render_tiles(
        &renderer,
        &device,
        &queue,
        &image,
        13,
        &BasicAdjustments::default(),
    );
    assert_eq!(tiled_off, tiled_default);
    assert_eq!(tiled_off, image.pixels());

    let runner = Runner::new(&device);
    let mut input = pixels(41, 19);
    input.extend(special_pixels());
    let frame = frame_of(&image);
    let positions: Vec<[f32; 4]> = (0..input.len() as u32)
        .map(|i| {
            let uv = pixel_uv(i % 41, i / 41 % 19, frame);
            [uv[0], uv[1], frame[0], frame[1]]
        })
        .collect();
    let bits =
        |v: &[[f32; 4]]| -> Vec<[u32; 4]> { v.iter().map(|p| p.map(f32::to_bits)).collect() };
    let a = runner.run_at(&device, &queue, &input, &positions, &off);
    let b = runner.run_at(
        &device,
        &queue,
        &input,
        &positions,
        &BasicAdjustments::default(),
    );
    assert_eq!(bits(&a), bits(&b));
    // Position must not matter while inactive.
    let moved = vec![[0.9, 0.1, 5.0, 3.0]; input.len()];
    let c = runner.run_at(&device, &queue, &input, &moved, &off);
    assert_eq!(bits(&a), bits(&c));
}

/// Paint `frames` (each with its own placement rect) into a w x h Rgba8Unorm target.
fn paint(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &ExposureRenderer,
    frames: &[filter_gpu::ExposureFrame],
    (w, h): (u32, u32),
) -> Vec<u8> {
    let output = device.create_texture(&wgpu::TextureDescriptor {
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
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(stride * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    let view = output.create_view(&Default::default());
    {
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
            renderer.paint(&mut pass, frame);
        }
    }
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
    queue.submit([encoder.finish()]);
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
    let mut out = Vec::new();
    for row in mapped.chunks_exact(stride as usize) {
        out.extend_from_slice(&row[..(w * 4) as usize]);
    }
    drop(mapped);
    staging.unmap();
    out
}

/// Opaque constant-colour image, so viewport sampling cannot contribute: only the
/// vignette varies the output.
fn flat(w: u32, h: u32) -> ImageBuffer {
    let pixel = [0.3_f32, 0.2, 0.1, 1.0].map(f16::from_f32);
    ImageBuffer::new(w, h, vec![pixel; (w * h) as usize]).unwrap()
}

/// 8-bit opaque viewport output of the CPU edit at the centre of pixel (x, y).
fn expected_8bit(settings: &BasicAdjustments, image: &ImageBuffer, x: u32, y: u32) -> [i32; 3] {
    let w = image.width();
    let p = image.pixels()[(y * w + x) as usize].map(f16::to_f32);
    let working = settings.pixel_at(p, pixel_uv(x, y, frame_of(image)), frame_of(image));
    let rgb = filter_core::color::rec2020_to_linear_srgb(working[..3].try_into().unwrap());
    rgb.map(|v| (filter_core::color::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as i32)
}
fn assert_close(
    actual: &[u8],
    expected: impl Fn(u32, u32) -> [i32; 3],
    (w, h): (u32, u32),
    what: &str,
) {
    for y in 0..h {
        for x in 0..w {
            let e = expected(x, y);
            for c in 0..3 {
                let got = i32::from(actual[((y * w + x) * 4) as usize + c]);
                assert!(
                    (got - e[c]).abs() <= 1,
                    "{what} ({x},{y}) channel {c}: {got} vs {e:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn viewport_proxy_and_region_frames_agree_and_match_cpu() {
    let (device, queue) = gpu();
    let renderer = ExposureRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let (w, h) = (37u32, 23u32);
    let full = flat(w, h);
    renderer.set_viewport(&queue, [0.0, 0.0, w as f32, h as f32]);
    let whole = [0.0, 0.0, 1.0, 1.0];
    for settings in [
        vignette(-0.8, 0.2, 0.5, 0.6),
        vignette(0.8, 0.5, -0.5, 0.4),
        vignette(-1.0, 0.0, 1.0, 1.0),
    ] {
        renderer.set_curves(&queue, &settings);
        renderer.set_lut(&queue, &settings).unwrap();
        let expected = |x, y| expected_8bit(&settings, &full, x, y);

        // Full-resolution texture.
        let source = renderer.upload(&device, &queue, &full);
        let frame = renderer.frame_region_adjusted(&device, &source, &settings, whole);
        let direct = paint(&device, &queue, &renderer, &[frame], (w, h));
        assert_close(&direct, expected, (w, h), "full");

        // A 10x6 proxy of the same 37x23 source (a different aspect).
        let proxy_image = flat(10, 6);
        let proxy = renderer
            .upload(&device, &queue, &proxy_image)
            .with_source_size(w, h);
        let frame = renderer.frame_region_adjusted(&device, &proxy, &settings, whole);
        let proxied = paint(&device, &queue, &renderer, &[frame], (w, h));
        assert_close(&proxied, expected, (w, h), "proxy");

        // Two full-resolution region textures laid side by side; the second one is
        // offset and unaligned (columns 20..37).
        let left = renderer
            .upload_region(
                &device,
                &queue,
                &full,
                filter_gpu::Tile {
                    x: 0,
                    y: 0,
                    width: 20,
                    height: h,
                },
            )
            .unwrap();
        let right = renderer
            .upload_region(
                &device,
                &queue,
                &full,
                filter_gpu::Tile {
                    x: 20,
                    y: 0,
                    width: w - 20,
                    height: h,
                },
            )
            .unwrap();
        let split = 20.0 / w as f32;
        let frames = [
            renderer.frame_region_placed(&device, &left, &settings, whole, [0.0, 0.0, split, 1.0]),
            renderer.frame_region_placed(
                &device,
                &right,
                &settings,
                whole,
                [split, 0.0, 1.0 - split, 1.0],
            ),
        ];
        let regions = paint(&device, &queue, &renderer, &frames, (w, h));
        assert_close(&regions, expected, (w, h), "regions");
        for (i, (a, b)) in direct.iter().zip(&regions).enumerate() {
            assert!(a.abs_diff(*b) <= 1, "full vs region byte {i}: {a} vs {b}");
        }
        for (i, (a, b)) in direct.iter().zip(&proxied).enumerate() {
            assert!(a.abs_diff(*b) <= 1, "full vs proxy byte {i}: {a} vs {b}");
        }
        // Finishing params are shared per renderer: switch them off for the neutral draw.
        let neutral = BasicAdjustments::default();
        renderer.set_curves(&queue, &neutral);
        renderer.set_lut(&queue, &neutral).unwrap();
        let plain = renderer.frame_region_adjusted(&device, &source, &neutral, whole);
        assert_ne!(
            direct,
            paint(&device, &queue, &renderer, &[plain], (w, h)),
            "the viewport vignette changed nothing"
        );
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn viewport_compare_before_side_has_no_vignette() {
    let (device, queue) = gpu();
    let renderer = ExposureRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let (w, h) = (37u32, 23u32);
    let full = flat(w, h);
    renderer.set_viewport(&queue, [0.0, 0.0, w as f32, h as f32]);
    let settings = vignette(-1.0, 0.0, 0.0, 0.5);
    renderer.set_curves(&queue, &settings);
    renderer.set_lut(&queue, &settings).unwrap();
    let source = renderer.upload(&device, &queue, &full);
    let whole = [0.0, 0.0, 1.0, 1.0];
    let frame = renderer.frame_region_adjusted(&device, &source, &settings, whole);
    let neutral = BasicAdjustments::default();
    let none = |x, y| expected_8bit(&neutral, &full, x, y);
    let edited = |x, y| expected_8bit(&settings, &full, x, y);
    // Everything before.
    renderer.set_before_until(&queue, f32::MAX);
    let all_before = paint(
        &device,
        &queue,
        &renderer,
        std::slice::from_ref(&frame),
        (w, h),
    );
    assert_close(&all_before, none, (w, h), "all before");
    // Split at x = 18: columns 0..18 are before, 18.. are edited.
    renderer.set_before_until(&queue, 18.0);
    let split = paint(
        &device,
        &queue,
        &renderer,
        std::slice::from_ref(&frame),
        (w, h),
    );
    let mixed = |x, y| if x < 18 { none(x, y) } else { edited(x, y) };
    assert_close(&split, mixed, (w, h), "split");
    // The vignette really darkens the right edge, so the sides differ.
    assert_ne!(none(36, 11), edited(36, 11));
    // Back to everything edited.
    renderer.set_before_until(&queue, 0.0);
    let all_after = paint(&device, &queue, &renderer, &[frame], (w, h));
    assert_close(&all_after, edited, (w, h), "all after");
}

fn collect_histogram(gpu: &mut GpuHistogram, device: &wgpu::Device) -> Histogram {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        device.poll(wgpu::PollType::Poll).unwrap();
        if let Some((_, result)) = gpu.collect().pop() {
            return result.unwrap();
        }
        assert!(Instant::now() < deadline, "histogram timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn histogram_with_vignette_matches_cpu_for_a_proxy_of_another_aspect() {
    let (device, queue) = gpu();
    let renderer = ExposureRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let proxy = image(67, 12);
    // The proxy is 67x12 but stands for a 4000x1500 source (aspect 2.67 vs 5.58).
    let frame = [4000.0, 1500.0];
    let source = renderer
        .upload(&device, &queue, &proxy)
        .with_source_size(4000, 1500);
    let mut gpu = GpuHistogram::new(&device).unwrap();
    let mut generation = 0;
    let own_frame_hist =
        Histogram::reference_preview(&proxy, &vignette(-0.8, 0.2, 0.5, 0.6)).unwrap();
    let mut differs = false;
    for settings in [
        vignette(-0.8, 0.2, 0.5, 0.6),
        vignette(0.7, 0.4, -1.0, 0.3),
        vignette(-0.5, 0.0, 1.0, 1.0),
        stacked(&Arc::new(film_lut(17, SHIFTED))),
        BasicAdjustments::default(),
    ] {
        generation += 1;
        assert!(
            gpu.try_submit(&device, &queue, &source, &settings, generation)
                .unwrap()
        );
        let actual = collect_histogram(&mut gpu, &device);
        let expected = Histogram::reference_preview_framed(&proxy, &settings, frame).unwrap();
        assert_eq!(actual.sampled, expected.sampled);
        assert_eq!(actual.invalid, expected.invalid);
        assert_eq!(actual.bins, expected.bins, "generation {generation}");
        assert_eq!(actual.clipped_low, expected.clipped_low);
        assert_eq!(actual.clipped_high, expected.clipped_high);
        if generation == 1 {
            // The aspect of the declared source matters: the proxy's own frame differs.
            differs = actual.bins != own_frame_hist.bins;
        }
    }
    assert!(differs, "source aspect had no effect on the histogram");
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn probe_with_vignette_matches_cpu_at_several_positions() {
    let (device, queue) = gpu();
    let mut probe = GpuProbe::new(&device).unwrap();
    let pixel = [0.2, 0.5, 1.3, 1.0];
    let mut generation = 0;
    let mut previous = Vec::new();
    for (frame, xys) in [
        (
            [37u32, 23],
            vec![[0, 0], [36, 0], [0, 22], [36, 22], [18, 11], [5, 17]],
        ),
        (
            [6000, 4000],
            vec![[0, 0], [5999, 3999], [3000, 2000], [100, 3900]],
        ),
    ] {
        for settings in [
            vignette(-0.9, 0.3, 0.0, 0.5),
            vignette(0.8, 0.0, 1.0, 0.2),
            vignette(-0.6, 0.6, -1.0, 0.9),
        ] {
            let mut rgbs = Vec::new();
            for xy in &xys {
                generation += 1;
                assert!(
                    probe.try_submit(&device, &queue, pixel, *xy, frame, &settings, generation)
                );
                let deadline = Instant::now() + Duration::from_secs(30);
                let actual = loop {
                    device.poll(wgpu::PollType::Poll).unwrap();
                    if let Some((_, result)) = probe.collect().pop() {
                        break result.unwrap();
                    }
                    assert!(Instant::now() < deadline, "probe timed out");
                    std::thread::sleep(Duration::from_millis(1));
                };
                let f = frame.map(|v| v as f32);
                let uv = pixel_uv(xy[0], xy[1], f);
                let expected = ProbeSample::reference_at(pixel, &settings, uv, f);
                match (actual, expected) {
                    (ProbeSample::Color { rgb: a, .. }, ProbeSample::Color { rgb: b, .. }) => {
                        for c in 0..3 {
                            assert!(
                                (a[c] - b[c]).abs() < 1e-4,
                                "{frame:?} {xy:?}: {a:?} != {b:?}"
                            );
                        }
                        assert_eq!(actual.rgb8(), expected.rgb8(), "{frame:?} {xy:?}");
                        rgbs.push(a);
                    }
                    (a, b) => panic!("{a:?} vs {b:?}"),
                }
            }
            // Different positions give different colours (the probe sees the position).
            assert!(rgbs.windows(2).any(|p| p[0] != p[1]), "{frame:?}");
            previous = rgbs;
        }
    }
    assert!(!previous.is_empty());
}
