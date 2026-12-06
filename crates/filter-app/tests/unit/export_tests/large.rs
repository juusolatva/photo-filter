//! Exports over 36MP, beyond the texture and full-readback limits, checked
//! one row or strip at a time.
use super::*;

/// Checkerboard of four gray levels in 73 × 71 pixel cells, with [`ALPHAS`]
/// cycling diagonally so every tile sees every alpha.
const LEVELS: [f32; 4] = [0.0625, 0.125, 0.25, 0.5];
fn level_at(x: u32, y: u32) -> usize {
    ((x / 73 + y / 71) % 4) as usize
}
fn alpha_at(x: u32, y: u32) -> usize {
    ((x + y) % 4) as usize
}

fn report(what: &str, case: &ExportCase, started: Instant) {
    let pixels = u64::from(case.source.width()) * u64::from(case.source.height());
    let tiles = TilePlan::new(
        case.source.width(),
        case.source.height(),
        &case.device.limits(),
        1024,
    )
    .unwrap()
    .tile_count();
    eprintln!(
        "Validated {pixels} {what} across {tiles} tiles in {:.2?}",
        started.elapsed()
    );
}

/// The ICC profile is embedded and camera metadata is absent.
fn check_metadata(icc: Option<Vec<u8>>, exif: Option<Vec<u8>>) {
    assert!(icc.is_some_and(|icc| !icc.is_empty()), "ICC profile");
    assert!(exif.is_none(), "unexpected camera metadata");
}

/// What one PNG bit depth must contain.
struct PngDepth {
    depth: png::BitDepth,
    /// The largest code value.
    max: f32,
    /// Whether channels are compared with the rounded expectation.
    round: bool,
    /// The allowed channel difference.
    tolerance: f32,
}
const PNG16: PngDepth = PngDepth {
    depth: png::BitDepth::Sixteen,
    max: 65535.0,
    round: true,
    tolerance: 1.0,
};
const PNG8: PngDepth = PngDepth {
    depth: png::BitDepth::Eight,
    max: 255.0,
    round: false,
    tolerance: 1.501,
};

/// A PNG row as code values.
fn row_samples(data: &[u8], depth: png::BitDepth) -> Vec<u16> {
    match depth {
        png::BitDepth::Sixteen => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b))
            .collect(),
        _ => data.iter().map(|b| u16::from(*b)).collect(),
    }
}

/// Exposure +1 doubles each level; the output is checked row by row
/// without allocating another full image.
fn check_large_png(case: &ExportCase, path: &std::path::Path, spec: &PngDepth) {
    let (w, h) = (case.source.width(), case.source.height());
    let mut reader = png_reader(path);
    let info = reader.info();
    assert_eq!((info.width, info.height), (w, h));
    let (icc, exif) = (info.icc_profile.clone(), info.exif_metadata.clone());
    check_metadata(
        icc.map(|icc| icc.into_owned()),
        exif.map(|exif| exif.into_owned()),
    );
    let color = reader.output_color_type();
    assert_eq!(color, (png::ColorType::Rgba, spec.depth));
    let expected_rgb = LEVELS.map(|v| {
        filter_core::color::rec2020_to_linear_srgb([v * 2.0; 3]).map(|c| {
            let code = filter_core::color::linear_to_srgb(c).clamp(0.0, 1.0) * spec.max;
            if spec.round { code.round() } else { code }
        })
    });
    let expected_alpha = ALPHAS.map(|v| (v * spec.max).round() as u16);
    for y in 0..h {
        let row = reader.next_row().unwrap().expect("missing output row");
        let samples = row_samples(row.data(), spec.depth);
        assert_eq!(samples.len(), w as usize * 4);
        for (x, actual) in (0..).zip(samples.as_chunks::<4>().0) {
            let expected = expected_rgb[level_at(x, y)];
            let close =
                (0..3).all(|c| (f32::from(actual[c]) - expected[c]).abs() <= spec.tolerance);
            assert!(close, "pixel {x},{y}: {actual:?} vs {expected:?}");
            assert_eq!(actual[3], expected_alpha[alpha_at(x, y)]);
        }
    }
    assert!(reader.next_row().unwrap().is_none());
    reader.finish().unwrap();
}

/// Lossless WebP reproduces PNG8 exactly, compared one row at a time.
fn check_large_webp_matches_png8(
    case: &ExportCase,
    webp: &std::path::Path,
    png8: &std::path::Path,
) {
    use image::ImageDecoder;
    let (w, h) = (case.source.width(), case.source.height());
    let mut decoder = image::codecs::webp::WebPDecoder::new(std::io::BufReader::new(
        std::fs::File::open(webp).unwrap(),
    ))
    .unwrap();
    assert_eq!(decoder.dimensions(), (w, h));
    assert_eq!(decoder.color_type(), image::ColorType::Rgba8);
    check_metadata(
        decoder.icc_profile().unwrap(),
        decoder.exif_metadata().unwrap(),
    );
    let rgba = image::DynamicImage::from_decoder(decoder)
        .unwrap()
        .into_rgba8();
    let mut png = png_reader(png8);
    for row in rgba.as_raw().chunks_exact(w as usize * 4) {
        assert_eq!(row, png.next_row().unwrap().unwrap().data());
    }
    assert!(png.next_row().unwrap().is_none());
    png.finish().unwrap();
}

/// TIFF strips match the PNG of the same bit depth, one strip and row at a
/// time; never a full output image.
fn check_large_tiff_matches_png(
    case: &ExportCase,
    tiff: &std::path::Path,
    bit_depth: BitDepth,
    reference: &std::path::Path,
) {
    use tiff::{decoder::DecodingResult, tags::Tag};
    let (w, h) = (case.source.width(), case.source.height());
    let file = std::io::BufReader::new(std::fs::File::open(tiff).unwrap());
    let mut decoder = tiff::decoder::Decoder::new(file).unwrap();
    assert_eq!(decoder.dimensions().unwrap(), (w, h));
    let extra = decoder.get_tag_u16_vec(Tag::ExtraSamples).unwrap();
    let orientation = decoder.get_tag_u32(Tag::Orientation).unwrap();
    assert_eq!((extra.as_slice(), orientation), ([2].as_slice(), 1));
    let icc = decoder.get_tag_u8_vec(Tag::IccProfile).unwrap();
    check_metadata(Some(icc), None);
    let mut reader = png_reader(reference);
    let png_depth = reader.output_color_type().1;
    let mut rows = 0;
    let row_samples_len = w as usize * 4;
    for strip in 0..decoder.strip_count().unwrap() {
        let (samples, depth): (Vec<u16>, _) = match decoder.read_chunk(strip).unwrap() {
            DecodingResult::U8(samples) => (
                samples.into_iter().map(u16::from).collect(),
                BitDepth::Eight,
            ),
            DecodingResult::U16(samples) => (samples, BitDepth::Sixteen),
            other => panic!("unexpected TIFF samples: {other:?}"),
        };
        assert_eq!(depth, bit_depth);
        for row in samples.chunks_exact(row_samples_len) {
            let expected = reader.next_row().unwrap().unwrap();
            assert_eq!(row, row_samples(expected.data(), png_depth).as_slice());
            rows += 1;
        }
    }
    assert_eq!(rows, h);
    assert!(reader.next_row().unwrap().is_none());
    reader.finish().unwrap();
}

/// JPEG flattens alpha onto white before encoding.
fn check_large_jpeg(case: &ExportCase, path: &std::path::Path) {
    use image::ImageDecoder;
    let w = case.source.width();
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(std::io::BufReader::new(
        std::fs::File::open(path).unwrap(),
    ))
    .unwrap();
    assert_eq!(decoder.dimensions(), (w, case.source.height()));
    assert_eq!(decoder.color_type(), image::ColorType::Rgb8);
    check_metadata(
        decoder.icc_profile().unwrap(),
        decoder.exif_metadata().unwrap(),
    );
    let mut rgb = vec![0; decoder.total_bytes() as usize];
    decoder.read_image(&mut rgb).unwrap();
    for (i, actual) in (0..).zip(rgb.as_chunks::<3>().0) {
        let (x, y) = (i % w, i / w);
        let level = LEVELS[level_at(x, y)] * 2.0;
        let alpha = ALPHAS[alpha_at(x, y)];
        let expected = (filter_core::color::linear_to_srgb(level * alpha + 1.0 - alpha) * 255.0)
            .round() as i32;
        for channel in actual {
            assert!(
                (i32::from(*channel) - expected).abs() <= 4,
                "JPEG pixel {x},{y}: {actual:?} vs {expected}"
            );
        }
    }
}

/// Heavy reduction still renders every source tile with bounded row state.
fn check_large_reduction(case: &ExportCase, path: &std::path::Path) {
    let expected = case.source.proxy(257);
    let adjusted: Vec<_> = expected
        .pixels()
        .iter()
        .map(|p| {
            [
                half::f16::from_f32(p[0].to_f32() * 2.0),
                half::f16::from_f32(p[1].to_f32() * 2.0),
                half::f16::from_f32(p[2].to_f32() * 2.0),
                p[3],
            ]
        })
        .collect();
    let mut encoded = Vec::new();
    filter_io::write_srgb_png(
        &mut encoded,
        expected.width(),
        expected.height(),
        None,
        filter_io::PngOptions::default(),
        [Ok(adjusted)],
    )
    .unwrap();
    assert_eq!(
        image::open(path).unwrap().into_rgba16(),
        image::load_from_memory(&encoded).unwrap().into_rgba16()
    );
}

/// A device whose texture limit is below the large source's edges.
fn limited_device() -> (wgpu::Device, wgpu::Queue) {
    filter_gpu::testing::software_device_with_limits(wgpu::Limits {
        max_texture_dimension_2d: 2048,
        ..Default::default()
    })
}

/// The 6101 × 6001 checkerboard source.
fn large_source() -> filter_core::ImageBuffer {
    let (w, h) = (6101_u32, 6001_u32);
    let pixels = (0..w * h).map(|i| {
        let (x, y) = (i % w, i / w);
        let level = LEVELS[level_at(x, y)];
        [level, level, level, ALPHAS[alpha_at(x, y)]].map(half::f16::from_f32)
    });
    filter_core::ImageBuffer::new(w, h, pixels.collect()).unwrap()
}

/// Run `export` and report how long its validation took.
fn timed(what: &str, case: &ExportCase, export: impl FnOnce()) {
    let started = Instant::now();
    export();
    report(what, case, started);
}

/// 16- and 8-bit PNG, then lossless WebP against the 8-bit PNG. Returns the
/// 16- and 8-bit PNG paths.
fn check_large_png_and_webp(
    case: &ExportCase,
    dir: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let png16 = dir.join("large.png");
    std::fs::write(&png16, b"old destination").unwrap();
    timed("PNG16 pixels", case, || {
        case.run(
            &png16,
            ExportFormat::Png(PngOptions::default()),
            Output::full(1024),
        );
        check_large_png(case, &png16, &PNG16);
    });
    let png8 = dir.join("large8.png");
    timed("PNG8 pixels", case, || {
        let options = PngOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        };
        case.run(&png8, ExportFormat::Png(options), Output::full(1024));
        check_large_png(case, &png8, &PNG8);
    });
    timed("lossless WebP pixels", case, || {
        let webp = dir.join("large.webp");
        case.run(
            &webp,
            ExportFormat::WebP(WebPOptions::default()),
            Output::full(1024),
        );
        check_large_webp_matches_png8(case, &webp, &png8);
    });
    (png16, png8)
}

#[test]
#[ignore = "requires a software GPU and about 800 MiB RAM; exercises >36MP image exports"]
fn large_image_exports_exceed_texture_and_full_readback_limits() {
    let (device, queue) = limited_device();
    let source = large_source();
    let (w, h) = (source.width(), source.height());
    assert!(w > device.limits().max_texture_dimension_2d);
    assert!(u64::from(w) * u64::from(h) * 8 > device.limits().max_buffer_size);
    let adjustments = BasicAdjustments::exposure(1.0).unwrap();
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &source,
        exif: None,
        adjustments: &adjustments,
    };
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let started = Instant::now();

    let (png16, png8) = check_large_png_and_webp(&case, dir);
    for (bit_depth, reference) in [(BitDepth::Eight, &png8), (BitDepth::Sixteen, &png16)] {
        timed(&format!("{bit_depth:?}-bit TIFF pixels"), &case, || {
            let tiff = dir.join("large.tiff");
            std::fs::write(&tiff, b"old destination").unwrap();
            let options = TiffOptions {
                bit_depth,
                ..Default::default()
            };
            case.run(&tiff, ExportFormat::Tiff(options), Output::full(1024));
            check_large_tiff_matches_png(&case, &tiff, bit_depth, reference);
        });
    }
    timed("JPEG pixels", &case, || {
        let jpeg = dir.join("large.jpg");
        let options = JpegOptions {
            quality: 100,
            dither_seed: None,
            ..Default::default()
        };
        case.run(&jpeg, ExportFormat::Jpeg(options), Output::full(1024));
        check_large_jpeg(&case, &jpeg);
    });
    let resize_started = Instant::now();
    let resized = dir.join("large-resized.png");
    let output = Output {
        tile_edge: 1024,
        resize: ExportResize::LongEdge(257),
    };
    case.run(&resized, ExportFormat::Png(PngOptions::default()), output);
    check_large_reduction(&case, &resized);
    eprintln!(
        "Validated 36.6MP reduction to 257 px across its tiles in {:.2?}",
        resize_started.elapsed()
    );
    report("pixels", &case, started);
}

#[test]
#[ignore = "requires a software GPU and about 800 MiB RAM; exercises >36MP image exports"]
fn large_image_exports_apply_a_65_cubed_lut_across_tiles() {
    let (device, queue) = limited_device();
    let source = large_source();
    let h = source.height();
    let adjustments = lut_snapshot(&film_lut(65), 1.0);
    let case = ExportCase {
        device: &device,
        queue: &queue,
        source: &source,
        exif: None,
        adjustments: &adjustments,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("large-lut.png");
    let started = Instant::now();
    case.run(
        &path,
        ExportFormat::Png(PngOptions::default()),
        Output::full(1024),
    );
    let expected = LEVELS.map(|v| {
        let gray = half::f16::from_f32(v);
        let pixel = working_pixel(&adjustments, [gray, gray, gray, half::f16::ONE]);
        encoded_srgb(pixel).map(|c| (c * 65535.0).round() as i32)
    });
    let mut reader = png_reader(&path);
    for y in 0..h {
        let row = reader.next_row().unwrap().expect("missing output row");
        for (x, bytes) in (0..).zip(row.data().as_chunks::<8>().0) {
            for c in 0..3 {
                let got = i32::from(u16::from_be_bytes([bytes[c * 2], bytes[c * 2 + 1]]));
                let want = expected[level_at(x, y)][c];
                assert!((got - want).abs() <= 128, "pixel {x},{y}: {got} vs {want}");
            }
        }
    }
    assert!(reader.next_row().unwrap().is_none());
    report("LUT pixels", &case, started);
}
