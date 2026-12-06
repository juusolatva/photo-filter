//! Rendered exports match CPU references in every format, size and tiling.
use super::*;

/// The tile size an export renders with, and its output size.
#[derive(Clone, Copy)]
struct Output {
    tile_edge: u32,
    resize: ExportResize,
}
impl Output {
    /// Full-size output rendered in `tile_edge` tiles.
    fn full(tile_edge: u32) -> Self {
        Self {
            tile_edge,
            resize: ExportResize::Full,
        }
    }
}

/// One captured source, metadata and adjustment snapshot to export.
#[derive(Clone, Copy)]
struct ExportCase<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    source: &'a filter_core::ImageBuffer,
    exif: Option<&'a [u8]>,
    adjustments: &'a BasicAdjustments,
}
impl ExportCase<'_> {
    /// Export through a fresh tile plan and check every tile reported completion.
    fn run(&self, path: &std::path::Path, format: ExportFormat, output: Output) {
        let (w, h) = (self.source.width(), self.source.height());
        let plan = TilePlan::new(w, h, &self.device.limits(), output.tile_edge).unwrap();
        let tiles = plan.tile_count();
        let completed = AtomicU64::new(0);
        let work = ExportWork {
            source: self.source,
            exif: self.exif,
            adjustments: self.adjustments,
            path,
            format,
            resize: output.resize,
            plan,
        };
        let progress = Progress {
            cancel: &AtomicBool::new(false),
            completed: &completed,
        };
        export_image(self.device, self.queue, &work, progress).unwrap();
        assert_eq!(completed.load(Ordering::Relaxed), tiles);
    }
    /// CPU reference for the adjusted source at the renderer's half-float boundary.
    fn adjusted_source(&self) -> filter_core::ImageBuffer {
        filter_core::ImageBuffer::new(
            self.source.width(),
            self.source.height(),
            self.source
                .pixels()
                .iter()
                .map(|p| {
                    self.adjustments
                        .pixel(p.map(half::f16::to_f32))
                        .map(half::f16::from_f32)
                })
                .collect(),
        )
        .unwrap()
    }
}

/// Little-endian TIFF-structured EXIF with orientation 6 (rotate 90°).
const EXIF: [u8; 26] = [
    73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
];
/// Exports bake orientation into pixels, so retained EXIF says "normal".
const NORMALIZED_EXIF: [u8; 26] = {
    let mut exif = EXIF;
    exif[18] = 1;
    exif
};
const JPEG: JpegOptions = JpegOptions {
    quality: 100,
    background: [81, 142, 203],
    dither_seed: None,
};

/// Renderer output before encoding: adjusted, then stored as half floats.
fn working_pixel(adjustments: &BasicAdjustments, original: [half::f16; 4]) -> [f32; 4] {
    adjustments
        .pixel(original.map(half::f16::to_f32))
        .map(|v| half::f16::from_f32(v).to_f32())
}
/// Clipped, encoded sRGB in [0, 1] for a working Rec.2020 pixel.
fn encoded_srgb([r, g, b, _]: [f32; 4]) -> [f32; 3] {
    filter_core::color::rec2020_to_linear_srgb([r, g, b])
        .map(|c| filter_core::color::linear_to_srgb(c).clamp(0.0, 1.0))
}

fn assert_samples_close<T: Copy + Into<i32> + std::fmt::Debug>(
    actual: &[T],
    expected: &[T],
    tolerance: i32,
    context: &str,
) {
    assert_eq!(actual.len(), expected.len(), "{context}");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            ((*a).into() - (*e).into()).abs() <= tolerance,
            "{context}: sample {i}: {a:?} vs {e:?}"
        );
    }
}

/// Decoded metadata: ICC always, EXIF only where the format retains it, and
/// orientation already applied.
fn assert_export_metadata(path: &std::path::Path, exif: Option<&[u8]>) {
    let reloaded = filter_io::decode(path).unwrap();
    assert!(reloaded.icc_profile.is_some());
    assert_eq!(reloaded.exif_bytes.as_deref(), exif);
    assert_eq!(
        reloaded.source_orientation,
        image::metadata::Orientation::NoTransforms
    );
}

fn png_reader(path: &std::path::Path) -> png::Reader<std::io::BufReader<std::fs::File>> {
    png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()))
        .read_info()
        .unwrap()
}

/// 16-bit PNG matches the CPU reference within half an 8-bit step; alpha is exact.
fn assert_png16_matches_cpu(case: &ExportCase, path: &std::path::Path) {
    let mut reader = png_reader(path);
    assert!(reader.info().icc_profile.is_some());
    assert_eq!(
        reader.info().exif_metadata.as_deref(),
        Some(NORMALIZED_EXIF.as_slice())
    );
    assert_eq!(
        reader.output_color_type(),
        (png::ColorType::Rgba, png::BitDepth::Sixteen)
    );
    for row in case
        .source
        .pixels()
        .chunks_exact(case.source.width() as usize)
    {
        let actual = reader.next_row().unwrap().unwrap();
        for (original, bytes) in row.iter().zip(actual.data().as_chunks::<8>().0) {
            let working = working_pixel(case.adjustments, *original);
            let expected = encoded_srgb(working).map(|c| (c * 65535.0).round() as i32);
            let actual: [u16; 4] =
                std::array::from_fn(|c| u16::from_be_bytes([bytes[c * 2], bytes[c * 2 + 1]]));
            for c in 0..3 {
                // Half-float rounding can differ by one ULP across CPU/GPU.
                // Bound final sRGB error to less than half an 8-bit step.
                assert!(
                    (i32::from(actual[c]) - expected[c]).abs() <= 128,
                    "{} != {}",
                    actual[c],
                    expected[c]
                );
            }
            assert_eq!(actual[3], (working[3] * 65535.0).round() as u16);
        }
    }
    assert!(reader.next_row().unwrap().is_none());
    reader.finish().unwrap();
}

/// 16-bit TIFF reproduces the 16-bit PNG at different tile sizes, without EXIF.
fn check_tiff16_matches_png16(case: &ExportCase, dir: &std::path::Path, png16: &std::path::Path) {
    for tile_edge in [17, 31] {
        let tiff = dir.join("adjusted16.tiff");
        case.run(
            &tiff,
            ExportFormat::Tiff(TiffOptions::default()),
            Output::full(tile_edge),
        );
        assert_export_metadata(&tiff, None);
        assert_eq!(
            image::open(&tiff).unwrap().into_rgba16(),
            image::open(png16).unwrap().into_rgba16()
        );
    }
}

/// 8-bit outputs are identical across tile sizes, with and without dithering.
fn check_8bit_formats_agree_across_tiles(case: &ExportCase, dir: &std::path::Path) {
    for seed in [None, Some(0)] {
        let mut previous = None;
        for tile_edge in [17, 31] {
            let actual = check_8bit_formats_agree(case, dir, seed, tile_edge);
            if let Some(previous) = previous {
                assert_eq!(
                    actual, previous,
                    "tile boundaries must not affect dithering"
                );
            }
            previous = Some(actual);
        }
    }
}

/// PNG8, lossless WebP and TIFF8 quantize identically and match the CPU
/// reference. Returns the shared RGBA8 output.
fn check_8bit_formats_agree(
    case: &ExportCase,
    dir: &std::path::Path,
    seed: Option<u64>,
    tile_edge: u32,
) -> image::RgbaImage {
    let png = dir.join("adjusted8.png");
    let options = PngOptions {
        bit_depth: BitDepth::Eight,
        dither_seed: seed,
    };
    case.run(&png, ExportFormat::Png(options), Output::full(tile_edge));
    assert_export_metadata(&png, Some(&NORMALIZED_EXIF));
    let actual = image::open(&png).unwrap();
    assert_eq!(actual.color(), image::ColorType::Rgba8);
    let actual = actual.into_rgba8();

    let webp = dir.join("adjusted.webp");
    let options = WebPOptions { dither_seed: seed };
    case.run(&webp, ExportFormat::WebP(options), Output::full(tile_edge));
    assert_export_metadata(&webp, Some(&NORMALIZED_EXIF));
    assert_eq!(
        image::open(&webp).unwrap().into_rgba8(),
        actual,
        "lossless WebP must preserve the same quantized pixels as PNG8"
    );

    // TIFF deliberately omits EXIF, even when the captured bytes are malformed.
    let tiff = dir.join("adjusted8.tif");
    let malformed = ExportCase {
        exif: Some(b"invalid EXIF"),
        ..*case
    };
    let options = TiffOptions {
        bit_depth: BitDepth::Eight,
        dither_seed: seed,
    };
    malformed.run(&tiff, ExportFormat::Tiff(options), Output::full(tile_edge));
    assert_eq!(image::open(&tiff).unwrap().into_rgba8(), actual);

    for (original, actual) in case.source.pixels().iter().zip(actual.pixels()) {
        let working = working_pixel(case.adjustments, *original);
        let expected = encoded_srgb(working);
        for c in 0..3 {
            // Up to 1.5 steps of dither/rounding plus CPU/GPU half-float error.
            assert!((f32::from(actual[c]) - expected[c] * 255.0).abs() <= 2.0);
        }
        assert_eq!(actual[3], (working[3] * 255.0).round() as u8);
    }
    actual
}

/// GPU JPEG matches the CPU encoder on the same adjusted pixels; alpha is
/// flattened onto the chosen background.
fn check_jpeg_matches_cpu_encoder(case: &ExportCase, dir: &std::path::Path) {
    let (w, h) = (case.source.width(), case.source.height());
    let jpeg = dir.join("adjusted.jpg");
    case.run(&jpeg, ExportFormat::Jpeg(JPEG), Output::full(17));
    let expected_path = dir.join("cpu.jpg");
    filter_io::write_srgb8_jpeg(
        std::fs::File::create(&expected_path).unwrap(),
        w,
        h,
        case.exif,
        JPEG,
        [Ok(case.adjusted_source().pixels().to_vec())],
    )
    .unwrap();
    let actual = filter_io::decode(&jpeg).unwrap();
    assert_eq!((actual.buffer.width(), actual.buffer.height()), (w, h));
    assert_eq!(
        actual.exif_bytes.as_deref(),
        Some(NORMALIZED_EXIF.as_slice())
    );
    assert!(actual.icc_profile.is_some());
    assert!(
        actual
            .buffer
            .pixels()
            .iter()
            .all(|p| p[3] == half::f16::ONE)
    );
    // Half-float CPU/GPU differences can cross RGB8 and DCT rounding
    // boundaries. Bound the decoded JPEG error in its 8-bit domain.
    assert_samples_close(
        image::open(&jpeg).unwrap().into_rgb8().as_raw(),
        image::open(&expected_path).unwrap().into_rgb8().as_raw(),
        4,
        "JPEG",
    );
}

/// Encode the CPU reference for `expected` pixels with the same format options.
fn write_reference(
    dir: &std::path::Path,
    format: ExportFormat,
    expected: &filter_core::ImageBuffer,
    exif: Option<&[u8]>,
) -> image::DynamicImage {
    let path = dir.join(format!("expected.{}", format.extension()));
    let output = std::fs::File::create(&path).unwrap();
    let (w, h) = (expected.width(), expected.height());
    let bands = [Ok(expected.pixels().to_vec())];
    match format {
        ExportFormat::Png(options) => filter_io::write_srgb_png(output, w, h, exif, options, bands),
        ExportFormat::Jpeg(options) => {
            filter_io::write_srgb8_jpeg(output, w, h, exif, options, bands)
        }
        ExportFormat::WebP(options) => {
            filter_io::write_srgb8_webp(output, w, h, exif, options, bands)
        }
        ExportFormat::Tiff(options) => filter_io::write_srgb_tiff(output, w, h, options, bands),
    }
    .unwrap();
    image::open(&path).unwrap()
}

/// Whether `format` writes 16-bit samples, and the allowed sample
/// difference from the CPU reference at that depth.
fn resize_tolerance(format: ExportFormat) -> (bool, i32) {
    match format {
        ExportFormat::Png(PngOptions {
            bit_depth: BitDepth::Sixteen,
            ..
        })
        | ExportFormat::Tiff(TiffOptions {
            bit_depth: BitDepth::Sixteen,
            ..
        }) => (true, 128),
        ExportFormat::Jpeg(_) => (false, 4),
        _ => (false, 2),
    }
}

/// Exports of `case` resized by `resize`, compared with the CPU-resized
/// `expected` image.
struct Resized<'a> {
    case: &'a ExportCase<'a>,
    dir: &'a std::path::Path,
    resize: ExportResize,
    expected: filter_core::ImageBuffer,
}
impl<'a> Resized<'a> {
    fn new(
        case: &'a ExportCase<'a>,
        dir: &'a std::path::Path,
        adjusted: &filter_core::ImageBuffer,
        resize: ExportResize,
    ) -> Self {
        let (ow, oh) = resize
            .dimensions(case.source.width(), case.source.height())
            .unwrap();
        let expected = adjusted.proxy(ow.max(oh));
        assert_eq!((expected.width(), expected.height()), (ow, oh));
        Self {
            case,
            dir,
            resize,
            expected,
        }
    }
    /// Export one resized image in `tile_edge` tiles and compare it with the
    /// CPU-resized reference. Returns its RGBA16 pixels for seam and
    /// identity checks.
    fn export(
        &self,
        format: ExportFormat,
        tile_edge: u32,
    ) -> image::ImageBuffer<image::Rgba<u16>, Vec<u16>> {
        let (case, expected, resize) = (self.case, &self.expected, self.resize);
        let path = self.dir.join(format!("resized.{}", format.extension()));
        case.run(&path, format, Output { tile_edge, resize });
        let actual = image::open(&path).unwrap();
        assert_eq!(
            (actual.width(), actual.height()),
            (expected.width(), expected.height())
        );
        let exif = (!matches!(format, ExportFormat::Tiff(_))).then_some(NORMALIZED_EXIF.as_slice());
        assert_export_metadata(&path, exif);
        let reference = write_reference(self.dir, format, expected, case.exif);
        let context = format!("{resize:?} {format:?}");
        match resize_tolerance(format) {
            (true, tolerance) => {
                let (a, e) = (actual.to_rgba16(), reference.into_rgba16());
                assert_samples_close(a.as_raw(), e.as_raw(), tolerance, &context);
            }
            (false, tolerance) => {
                let (a, e) = (actual.to_rgba8(), reference.into_rgba8());
                assert_samples_close(a.as_raw(), e.as_raw(), tolerance, &context);
            }
        }
        actual.into_rgba16()
    }
    /// The same output across tile sizes: tile seams never change it.
    fn seamless(&self, format: ExportFormat) -> image::ImageBuffer<image::Rgba<u16>, Vec<u16>> {
        let first = self.export(format, 7);
        for edge in [17, 31] {
            let pixels = self.export(format, edge);
            assert_eq!(pixels, first, "tile seams changed resized output");
        }
        first
    }
}

fn resize_formats() -> [ExportFormat; 6] {
    [
        ExportFormat::Png(PngOptions::default()),
        ExportFormat::Png(PngOptions {
            bit_depth: BitDepth::Eight,
            dither_seed: Some(42),
        }),
        ExportFormat::WebP(WebPOptions {
            dither_seed: Some(42),
        }),
        ExportFormat::Tiff(TiffOptions::default()),
        ExportFormat::Tiff(TiffOptions {
            bit_depth: BitDepth::Eight,
            dither_seed: Some(42),
        }),
        ExportFormat::Jpeg(JPEG),
    ]
}

/// Resize happens after the captured nonlinear adjustments, across formats and
/// tile boundaries; identity sizes bypass filtering.
fn check_resized_exports_match_cpu(case: &ExportCase, dir: &std::path::Path) {
    let adjusted = case.adjusted_source();
    let mut full_outputs = Vec::new();
    for resize in [
        ExportResize::Full,
        ExportResize::Percentage(100),
        ExportResize::LongEdge(1000),
        ExportResize::Percentage(50),
        ExportResize::LongEdge(20),
        ExportResize::Percentage(1),
    ] {
        let resized = Resized::new(case, dir, &adjusted, resize);
        let identity = matches!(
            resize,
            ExportResize::Percentage(100) | ExportResize::LongEdge(1000)
        );
        for (index, format) in resize_formats().into_iter().enumerate() {
            let pixels = resized.seamless(format);
            if resize == ExportResize::Full {
                full_outputs.push(pixels.clone());
            }
            let bypassed = !identity || pixels == full_outputs[index];
            assert!(bypassed, "identity size must bypass filtering");
        }
    }
}

#[test]
#[ignore = "requires a software GPU"]
fn image_exports_render_the_captured_basic_adjustments() {
    let (device, queue) = filter_gpu::testing::software_device();
    let (w, h) = (53, 11);
    let image = filter_core::ImageBuffer::new(
        w,
        h,
        (0..w * h)
            .map(|i| {
                let x = (i % w) as f32 / (w - 1) as f32;
                [
                    x * 0.4 + 0.02,
                    x * 0.2 + 0.1,
                    0.3,
                    [0.0, 0.25, 0.5, 1.0][i as usize % 4],
                ]
                .map(half::f16::from_f32)
            })
            .collect(),
    )
    .unwrap();
    let mut edit = filter_core::edit::EditState::default();
    edit.calibration.exposure = 0.4;
    edit.calibration.temperature = 0.3;
    edit.calibration.tint = -0.2;
    edit.tone.brightness = 0.5;
    edit.tone.contrast = 0.4;
    edit.tone.highlights = -0.3;
    edit.tone.shadows = 0.2;
    edit.tone.whites = -0.1;
    edit.tone.blacks = 0.15;
    edit.color.scalars.vibrance = 0.5;
    edit.color.scalars.saturation = 0.2;
    edit.curves.master.0 = vec![[0.0, 0.03], [0.4, 0.5], [1.0, 0.97]];
    edit.curves.green.0 = vec![[0.0, 0.0], [0.6, 0.5], [1.0, 1.0]];
    let snapshot = BasicAdjustments::new(&edit).unwrap();
    assert!(snapshot.curves().is_some());
    edit.calibration.exposure = -5.0;
    assert_ne!(
        snapshot.pixel([0.2; 4]),
        BasicAdjustments::new(&edit).unwrap().pixel([0.2; 4])
    );
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    // The captured source metadata must travel through the tiled export too.
    let exif = EXIF;
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &image,
        exif: Some(&exif),
        adjustments: &snapshot,
    };
    let png16 = dir.join("adjusted.png");
    case.run(
        &png16,
        ExportFormat::Png(PngOptions::default()),
        Output::full(17),
    );
    assert_png16_matches_cpu(&case, &png16);
    assert_eq!(exif[18], 6, "export must not mutate the source metadata");
    check_tiff16_matches_png16(&case, dir, &png16);
    check_8bit_formats_agree_across_tiles(&case, dir);
    check_jpeg_matches_cpu_encoder(&case, dir);
    check_resized_exports_match_cpu(&case, dir);
}

/// Alpha levels shared by the gradient and the large checkerboard sources.
const ALPHAS: [f32; 4] = [0.0, 0.25, 0.5, 1.0];

/// A film-like lattice (slope below 3, cross-channel terms) of N^3 nodes.
fn film_lut(n: usize) -> std::sync::Arc<filter_core::lut::CubeLut> {
    let mut texels = Vec::with_capacity(3 * n * n * n);
    let s = (n - 1) as f32;
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let [x, y, z] = [r, g, b].map(|v| v as f32 / s);
                let out = [
                    0.9 * x.powf(1.1) + 0.04 * y + 0.037,
                    0.05 + 0.85 * y + 0.1 * (z - x),
                    0.1 + 0.7 * z + 0.15 * x * y,
                ];
                texels.extend(out.map(|v| half::f16::from_f32(v).to_bits()));
            }
        }
    }
    std::sync::Arc::new(
        filter_core::lut::CubeLut::new(filter_core::lut::LutHeader::unit(n, "film"), texels)
            .unwrap(),
    )
}
fn lut_snapshot(
    lut: &std::sync::Arc<filter_core::lut::CubeLut>,
    exposure: f32,
) -> BasicAdjustments {
    let mut edit = filter_core::edit::EditState::default();
    edit.calibration.exposure = exposure;
    edit.finishing.lut = filter_core::lut::LutSlot::Cube(lut.clone());
    BasicAdjustments::new(&edit).unwrap()
}
fn gradient_source(w: u32, h: u32) -> filter_core::ImageBuffer {
    filter_core::ImageBuffer::new(
        w,
        h,
        (0..w * h)
            .map(|i| {
                let x = (i % w) as f32 / (w - 1) as f32;
                let y = (i / w) as f32 / (h - 1) as f32;
                [
                    0.3 + x * 0.4,
                    0.35 + y * 0.25,
                    0.5 - x * 0.2 + y * 0.1,
                    ALPHAS[i as usize % 4],
                ]
                .map(half::f16::from_f32)
            })
            .collect(),
    )
    .unwrap()
}

#[test]
#[ignore = "requires a software GPU"]
fn image_exports_render_the_captured_lut_in_every_format_and_resize() {
    let (device, queue) = filter_gpu::testing::software_device();
    let image = gradient_source(53, 11);
    let snapshot = lut_snapshot(&film_lut(17), 0.3);
    let exposure_only = BasicAdjustments::exposure(0.3).unwrap();
    assert!(
        image
            .pixels()
            .iter()
            .any(|p| snapshot.pixel(p.map(half::f16::to_f32))[..3]
                != exposure_only.pixel(p.map(half::f16::to_f32))[..3]),
        "the LUT must change the export"
    );
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let exif = EXIF;
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &image,
        exif: Some(&exif),
        adjustments: &snapshot,
    };
    let png16 = dir.join("lut.png");
    case.run(
        &png16,
        ExportFormat::Png(PngOptions::default()),
        Output::full(17),
    );
    assert_png16_matches_cpu(&case, &png16);
    check_tiff16_matches_png16(&case, dir, &png16);
    check_8bit_formats_agree_across_tiles(&case, dir);
    check_jpeg_matches_cpu_encoder(&case, dir);
    check_resized_exports_match_cpu(&case, dir);
}

#[test]
#[ignore = "requires a software GPU"]
fn export_snapshot_keeps_the_lut_captured_before_a_later_edit() {
    let (device, queue) = filter_gpu::testing::software_device();
    let image = gradient_source(40, 9);
    let first = film_lut(17);
    let snapshot = lut_snapshot(&first, 0.0);
    // A later edit swaps the LUT; the captured snapshot is unaffected.
    let later = lut_snapshot(&film_lut(33), 0.0);
    assert_ne!(
        snapshot.pixel([0.4, 0.3, 0.2, 1.0]),
        later.pixel([0.4, 0.3, 0.2, 1.0])
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.png");
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &image,
        exif: None,
        adjustments: &snapshot,
    };
    case.run(
        &path,
        ExportFormat::Png(PngOptions::default()),
        Output::full(13),
    );
    let mut reader = png_reader(&path);
    for row in image.pixels().as_chunks::<40>().0 {
        let actual = reader.next_row().unwrap().unwrap();
        for (original, bytes) in row.iter().zip(actual.data().as_chunks::<8>().0) {
            let expected = encoded_srgb(working_pixel(&snapshot, *original))
                .map(|c| (c * 65535.0).round() as i32);
            for c in 0..3 {
                let got = i32::from(u16::from_be_bytes([bytes[c * 2], bytes[c * 2 + 1]]));
                assert!((got - expected[c]).abs() <= 128, "{got} vs {}", expected[c]);
            }
        }
    }
}

fn vignette_snapshot(amount: f32) -> BasicAdjustments {
    let mut edit = filter_core::edit::EditState::default();
    edit.finishing.vignette_amount = amount;
    edit.finishing.vignette_midpoint = 0.3;
    edit.finishing.vignette_feather = 0.5;
    BasicAdjustments::new(&edit).unwrap()
}

/// The 16-bit RGB of a PNG export of `image` rendered in `tile_edge` tiles,
/// each pixel checked against the CPU vignette reference.
fn read_vignette_png(
    path: &std::path::Path,
    image: &filter_core::ImageBuffer,
    snapshot: &BasicAdjustments,
    tile_edge: u32,
) -> Vec<[u16; 3]> {
    let (w, h) = (image.width(), image.height());
    let frame = [w as f32, h as f32];
    let mut reader = png_reader(path);
    let mut rgb = Vec::new();
    for y in 0..h {
        let row = reader.next_row().unwrap().unwrap();
        for (x, bytes) in (0..).zip(row.data().as_chunks::<8>().0) {
            let original = image.pixels()[(y * w + x) as usize];
            let uv = filter_core::cpu_eval::pixel_uv(x, y, frame);
            let working = snapshot
                .pixel_at(original.map(half::f16::to_f32), uv, frame)
                .map(|v| half::f16::from_f32(v).to_f32());
            let expected = encoded_srgb(working).map(|c| (c * 65535.0).round() as i32);
            let actual: [u16; 3] =
                std::array::from_fn(|c| u16::from_be_bytes([bytes[c * 2], bytes[c * 2 + 1]]));
            let close = (0..3).all(|c| (i32::from(actual[c]) - expected[c]).abs() <= 128);
            assert!(
                close,
                "tile {tile_edge} pixel ({x}, {y}): {actual:?} vs {expected:?}"
            );
            rgb.push(actual);
        }
    }
    reader.finish().unwrap();
    rgb
}

/// Corners are darker than a vignette-free render of the same pixel and the
/// centre is untouched. The gradient brightens toward the right, so compare
/// against the same position without the vignette instead of across columns.
fn check_vignette_shape(rgb: &[[u16; 3]], image: &filter_core::ImageBuffer) {
    let (w, h) = (image.width(), image.height());
    let at = |x: u32, y: u32| rgb[(y * w + x) as usize];
    let plain = BasicAdjustments::default();
    let neutral = |x: u32, y: u32| {
        encoded_srgb(plain.pixel(image.pixels()[(y * w + x) as usize].map(half::f16::to_f32)))
            .map(|c| (c * 65535.0).round() as i32)
    };
    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
        let (dark, plain) = (at(x, y), neutral(x, y));
        assert!(
            (0..3).all(|c| i32::from(dark[c]) < plain[c]),
            "corner ({x}, {y}) is darker than without the vignette"
        );
    }
    let (centre, centre_plain) = (at(w / 2, h / 2), neutral(w / 2, h / 2));
    let untouched = (0..3).all(|c| (i32::from(centre[c]) - centre_plain[c]).abs() <= 128);
    assert!(
        untouched,
        "centre is untouched: {centre:?} vs {centre_plain:?}"
    );
}

#[test]
#[ignore = "requires a software GPU"]
fn image_exports_apply_the_vignette_relative_to_the_whole_image_across_tiles() {
    let (device, queue) = filter_gpu::testing::software_device();
    let image = gradient_source(53, 11);
    let snapshot = vignette_snapshot(-0.8);
    assert!(snapshot.vignette().is_some());
    let directory = tempfile::tempdir().unwrap();
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &image,
        exif: None,
        adjustments: &snapshot,
    };
    let mut exports = Vec::new();
    // Tile edges that do not divide the image: the gain must not restart per tile.
    for tile_edge in [13, 17] {
        let path = directory.path().join(format!("vignette{tile_edge}.png"));
        case.run(
            &path,
            ExportFormat::Png(PngOptions::default()),
            Output::full(tile_edge),
        );
        let rgb = read_vignette_png(&path, &image, &snapshot, tile_edge);
        check_vignette_shape(&rgb, &image);
        exports.push(rgb);
    }
    assert_eq!(
        exports[0], exports[1],
        "tile size does not change the result"
    );
}

#[path = "large.rs"]
mod large;
