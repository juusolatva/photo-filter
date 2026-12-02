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

/// Exposure +1 doubles each level; 16-bit output is checked row by row.
fn check_large_png16(case: &ExportCase, path: &std::path::Path) {
    let (w, h) = (case.source.width(), case.source.height());
    let mut reader = png_reader(path);
    assert_eq!((reader.info().width, reader.info().height), (w, h));
    assert_eq!(
        reader.output_color_type(),
        (png::ColorType::Rgba, png::BitDepth::Sixteen)
    );
    assert!(reader.info().icc_profile.is_some());
    assert!(reader.info().exif_metadata.is_none());
    let expected_rgb = LEVELS.map(|v| {
        filter_core::color::rec2020_to_linear_srgb([v * 2.0; 3]).map(|c| {
            (filter_core::color::linear_to_srgb(c).clamp(0.0, 1.0) * 65535.0).round() as i32
        })
    });
    let expected_alpha = ALPHAS.map(|v| (v * 65535.0).round() as u16);
    for y in 0..h {
        let row = reader.next_row().unwrap().expect("missing output row");
        assert_eq!(row.data().len(), w as usize * 8);
        for (x, pixel) in (0..).zip(row.data().as_chunks::<8>().0) {
            let actual: [u16; 4] =
                std::array::from_fn(|c| u16::from_be_bytes([pixel[c * 2], pixel[c * 2 + 1]]));
            let expected = expected_rgb[level_at(x, y)];
            for c in 0..3 {
                assert!(
                    (i32::from(actual[c]) - expected[c]).abs() <= 1,
                    "pixel {x},{y}: {actual:?}"
                );
            }
            assert_eq!(actual[3], expected_alpha[alpha_at(x, y)]);
        }
    }
    assert!(reader.next_row().unwrap().is_none());
    reader.finish().unwrap();
}

fn check_large_png8(case: &ExportCase, path: &std::path::Path) {
    let (w, h) = (case.source.width(), case.source.height());
    let mut reader = png_reader(path);
    assert_eq!((reader.info().width, reader.info().height), (w, h));
    assert_eq!(
        reader.output_color_type(),
        (png::ColorType::Rgba, png::BitDepth::Eight)
    );
    assert!(reader.info().icc_profile.is_some());
    let expected_rgb = LEVELS.map(|v| {
        filter_core::color::rec2020_to_linear_srgb([v * 2.0; 3])
            .map(|c| filter_core::color::linear_to_srgb(c).clamp(0.0, 1.0) * 255.0)
    });
    let expected_alpha = ALPHAS.map(|v| (v * 255.0).round() as u8);
    for y in 0..h {
        let row = reader.next_row().unwrap().expect("missing PNG8 row");
        assert_eq!(row.data().len(), w as usize * 4);
        for (x, actual) in (0..).zip(row.data().as_chunks::<4>().0) {
            let expected = expected_rgb[level_at(x, y)];
            for c in 0..3 {
                assert!(
                    (f32::from(actual[c]) - expected[c]).abs() <= 1.501,
                    "PNG8 pixel {x},{y}: {actual:?} vs {expected:?}"
                );
            }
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
    assert!(decoder.icc_profile().unwrap().is_some());
    assert!(decoder.exif_metadata().unwrap().is_none());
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
    let (w, h) = (case.source.width(), case.source.height());
    let mut decoder =
        tiff::decoder::Decoder::new(std::io::BufReader::new(std::fs::File::open(tiff).unwrap()))
            .unwrap();
    assert_eq!(decoder.dimensions().unwrap(), (w, h));
    assert_eq!(
        decoder
            .get_tag_u16_vec(tiff::tags::Tag::ExtraSamples)
            .unwrap(),
        [2]
    );
    assert_eq!(
        decoder.get_tag_u32(tiff::tags::Tag::Orientation).unwrap(),
        1
    );
    assert!(
        !decoder
            .get_tag_u8_vec(tiff::tags::Tag::IccProfile)
            .unwrap()
            .is_empty()
    );
    let mut reader = png_reader(reference);
    let mut rows = 0;
    let row_samples = w as usize * 4;
    for strip in 0..decoder.strip_count().unwrap() {
        match decoder.read_chunk(strip).unwrap() {
            tiff::decoder::DecodingResult::U8(samples) => {
                assert_eq!(bit_depth, BitDepth::Eight);
                for row in samples.chunks_exact(row_samples) {
                    assert_eq!(row, reader.next_row().unwrap().unwrap().data());
                    rows += 1;
                }
            }
            tiff::decoder::DecodingResult::U16(samples) => {
                assert_eq!(bit_depth, BitDepth::Sixteen);
                for row in samples.chunks_exact(row_samples) {
                    let expected = reader.next_row().unwrap().unwrap();
                    let expected: Vec<u16> = expected
                        .data()
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| u16::from_be_bytes(*b))
                        .collect();
                    assert_eq!(row, expected.as_slice());
                    rows += 1;
                }
            }
            other => panic!("unexpected TIFF samples: {other:?}"),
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
    assert!(decoder.icc_profile().unwrap().is_some());
    assert!(decoder.exif_metadata().unwrap().is_none());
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

#[test]
#[ignore = "requires a software GPU and about 800 MiB RAM; exercises >36MP image exports"]
fn large_image_exports_exceed_texture_and_full_readback_limits() {
    let (device, queue) = filter_gpu::testing::software_device_with_limits(wgpu::Limits {
        max_texture_dimension_2d: 2048,
        ..Default::default()
    });
    let (w, h) = (6101_u32, 6001_u32);
    assert!(w > device.limits().max_texture_dimension_2d);
    assert!(u64::from(w) * u64::from(h) * 8 > device.limits().max_buffer_size);
    let source = filter_core::ImageBuffer::new(
        w,
        h,
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let level = LEVELS[level_at(x, y)];
                [level, level, level, ALPHAS[alpha_at(x, y)]].map(half::f16::from_f32)
            })
            .collect(),
    )
    .unwrap();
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

    let png16 = dir.join("large.png");
    std::fs::write(&png16, b"old destination").unwrap();
    case.run(
        &png16,
        ExportFormat::Png(PngOptions::default()),
        1024,
        ExportResize::Full,
    );
    // Verify every decoded output pixel without allocating another full image.
    check_large_png16(&case, &png16);

    let png8_started = Instant::now();
    let png8 = dir.join("large8.png");
    let options = PngOptions {
        bit_depth: BitDepth::Eight,
        ..Default::default()
    };
    case.run(&png8, ExportFormat::Png(options), 1024, ExportResize::Full);
    check_large_png8(&case, &png8);
    report("PNG8 pixels", &case, png8_started);

    let webp_started = Instant::now();
    let webp = dir.join("large.webp");
    case.run(
        &webp,
        ExportFormat::WebP(WebPOptions::default()),
        1024,
        ExportResize::Full,
    );
    check_large_webp_matches_png8(&case, &webp, &png8);
    report("lossless WebP pixels", &case, webp_started);

    for (bit_depth, reference) in [(BitDepth::Eight, &png8), (BitDepth::Sixteen, &png16)] {
        let tiff_started = Instant::now();
        let tiff = dir.join("large.tiff");
        std::fs::write(&tiff, b"old destination").unwrap();
        let options = TiffOptions {
            bit_depth,
            ..Default::default()
        };
        case.run(&tiff, ExportFormat::Tiff(options), 1024, ExportResize::Full);
        check_large_tiff_matches_png(&case, &tiff, bit_depth, reference);
        report(
            &format!("{bit_depth:?}-bit TIFF pixels"),
            &case,
            tiff_started,
        );
    }

    let jpeg_started = Instant::now();
    let jpeg = dir.join("large.jpg");
    let options = JpegOptions {
        quality: 100,
        dither_seed: None,
        ..Default::default()
    };
    case.run(&jpeg, ExportFormat::Jpeg(options), 1024, ExportResize::Full);
    check_large_jpeg(&case, &jpeg);
    report("JPEG pixels", &case, jpeg_started);

    let resize_started = Instant::now();
    let resized = dir.join("large-resized.png");
    case.run(
        &resized,
        ExportFormat::Png(PngOptions::default()),
        1024,
        ExportResize::LongEdge(257),
    );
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
    let (device, queue) = filter_gpu::testing::software_device_with_limits(wgpu::Limits {
        max_texture_dimension_2d: 2048,
        ..Default::default()
    });
    let (w, h) = (6101_u32, 6001_u32);
    let source = filter_core::ImageBuffer::new(
        w,
        h,
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let level = LEVELS[level_at(x, y)];
                [level, level, level, ALPHAS[alpha_at(x, y)]].map(half::f16::from_f32)
            })
            .collect(),
    )
    .unwrap();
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
        1024,
        ExportResize::Full,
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
