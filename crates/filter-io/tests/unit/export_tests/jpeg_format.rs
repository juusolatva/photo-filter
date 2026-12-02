//! JPEG: alpha compositing, dither, quality, validation and cancellation.
use super::*;

#[test]
fn jpeg_cancellation_interrupts_conversion_within_one_large_band() {
    let mut output = Vec::new();
    let mut requests = 0;
    let bands = std::iter::from_fn(|| {
        requests += 1;
        assert_eq!(requests, 1, "cancel before requesting the next band");
        Some(Ok(vec![[f16::ONE; 4]; 256 * 64]))
    });
    let mut checkpoints = 0;
    let error = write_srgb8_jpeg_cancellable(
        &mut output,
        256,
        64,
        None,
        JpegOptions::default(),
        bands,
        || {
            checkpoints += 1;
            // Initial check, band check, first conversion chunk, second chunk.
            checkpoints == 4
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "Export cancelled");
    assert_eq!(checkpoints, 4);
    assert_eq!(requests, 1);
    assert!(
        output.is_empty(),
        "cancel conversion before encoding starts"
    );

    let bands = std::iter::from_fn(|| -> Option<Result<Vec<[f16; 4]>>> {
        panic!("an already cancelled export must not request pixels")
    });
    assert!(
        write_srgb8_jpeg_cancellable(
            &mut output,
            1,
            1,
            None,
            JpegOptions::default(),
            bands,
            || true,
        )
        .is_err()
    );
    assert!(output.is_empty());
}

#[test]
fn jpeg_dither_preserves_solid_backgrounds_and_clipped_black_and_white() {
    for seed in [0, 42, u64::MAX] {
        for index in 0..256 {
            let background = [index as u8, (255 - index) as u8, (index / 2) as u8];
            let linear = background.map(|c| srgb_to_linear(f32::from(c) / 255.0));
            assert_eq!(
                jpeg_pixel(
                    [f16::NAN, f16::INFINITY, f16::NEG_INFINITY, f16::ZERO],
                    linear,
                    Some(seed),
                    index
                ),
                background,
            );
            for (value, expected) in [(-4.0, 0), (0.0, 0), (1.0, 255), (4.0, 255)] {
                assert_eq!(
                    jpeg_pixel(
                        [value, value, value, 1.0].map(f16::from_f32),
                        linear,
                        Some(seed),
                        index
                    ),
                    [expected; 3]
                );
            }
        }
    }
    // Verify default dithering does not create AC detail in uniform JPEGs.
    for (pixel, expected) in [
        ([0.0, 0.0, 0.0, 0.0], 255),
        ([1.0; 4], 255),
        ([0.0, 0.0, 0.0, 1.0], 0),
    ] {
        let mut output = Vec::new();
        write_srgb8_jpeg(
            &mut output,
            64,
            64,
            None,
            JpegOptions::default(),
            [Ok(vec![pixel.map(f16::from_f32); 64 * 64])],
        )
        .unwrap();
        let rgb = image::load_from_memory(&output).unwrap().into_rgb8();
        assert!(rgb.pixels().all(|p| p.0 == [expected; 3]));
    }
}

#[test]
fn jpeg_nonfinite_rgb_quantizes_without_panicking() {
    // A NaN input to f32::clamp propagates NaN; only invalid bounds panic.
    // JPEG quantization maps NaN color to zero through Rust's saturating cast.
    for alpha in [0.5, 1.0] {
        let pixel = [f16::NAN, f16::NAN, f16::NAN, f16::from_f32(alpha)];
        assert_eq!(jpeg_pixel(pixel, [1.0; 3], Some(0), 0), [0; 3]);
        let mut output = Vec::new();
        write_srgb8_jpeg(
            &mut output,
            8,
            8,
            None,
            JpegOptions::default(),
            [Ok(vec![pixel; 64])],
        )
        .unwrap();
        let rgb = image::load_from_memory(&output).unwrap().into_rgb8();
        assert!(rgb.pixels().all(|p| p.0 == [0; 3]));
    }
}

#[test]
fn jpeg_composites_linear_light_and_preserves_profile_and_normalized_exif() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("export.jpg");
    let options = JpegOptions {
        quality: 100,
        background: [128, 64, 192],
        dither_seed: None,
    };
    for little_endian in [true, false] {
        for orientation in 1..=8 {
            let exif = source_exif(little_endian, Some(orientation));
            // Uniform patches avoid JPEG ringing; transparency must ignore hidden RGB.
            for (pixel, expected) in [
                ([0.0, 0.0, 0.0, 0.5], [92, 44, 140]),
                ([8.0, -2.0, 4.0, 0.0], options.background),
                ([0.25, 0.25, 0.25, 1.0], [137; 3]),
            ] {
                write_srgb8_jpeg(
                    std::fs::File::create(&path).unwrap(),
                    17,
                    9,
                    Some(&exif),
                    options,
                    [Ok(vec![pixel.map(f16::from_f32); 17 * 9])],
                )
                .unwrap();
                let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(
                    std::fs::read(&path).unwrap(),
                ))
                .unwrap();
                assert_eq!(decoder.dimensions(), (17, 9));
                assert_eq!(decoder.color_type(), image::ColorType::Rgb8);
                let profile =
                    ColorProfile::new_from_slice(&decoder.icc_profile().unwrap().unwrap()).unwrap();
                let mut expected_profile = ColorProfile::new_srgb();
                expected_profile.creation_date_time = profile.creation_date_time;
                assert_eq!(
                    profile.encode().unwrap(),
                    expected_profile.encode().unwrap()
                );
                let mut normalized = exif.clone();
                let _ = image::metadata::Orientation::remove_from_exif_chunk(&mut normalized);
                assert_eq!(decoder.exif_metadata().unwrap().unwrap(), normalized);
                let rgb = image::DynamicImage::from_decoder(decoder)
                    .unwrap()
                    .into_rgb8();
                for actual in rgb.pixels() {
                    for c in 0..3 {
                        assert!(
                            (i16::from(actual[c]) - i16::from(expected[c])).abs() <= 2,
                            "{actual:?} vs {expected:?}"
                        );
                    }
                }
                let reloaded = crate::decode(&path).unwrap();
                assert_eq!(
                    reloaded.source_orientation,
                    image::metadata::Orientation::NoTransforms
                );
                assert_eq!((reloaded.buffer.width(), reloaded.buffer.height()), (17, 9));
                assert!(reloaded.buffer.pixels().iter().all(|p| p[3] == f16::ONE));
                assert_eq!(exif, source_exif(little_endian, Some(orientation)));
            }
        }
    }
}

#[test]
fn jpeg_quality_changes_compression_and_dither_is_seeded_and_band_independent() {
    let pixels: Vec<_> = (0..64 * 33)
        .map(|i| {
            let value = ((i * 37 % 256) as f32 / 255.0) * 0.5;
            [value, value, value, 1.0].map(f16::from_f32)
        })
        .collect();
    let encode = |quality, bands| {
        let mut output = Vec::new();
        write_srgb8_jpeg(
            &mut output,
            64,
            33,
            None,
            JpegOptions {
                quality,
                ..Default::default()
            },
            bands,
        )
        .unwrap();
        output
    };
    let high = encode(100, vec![Ok(pixels.clone())]);
    let low = encode(10, vec![Ok(pixels.clone())]);
    assert!(high.len() > low.len() * 2);
    let split = encode(100, pixels.chunks(71).map(|p| Ok(p.to_vec())).collect());
    let decode = |bytes: Vec<u8>| image::load_from_memory(&bytes).unwrap().into_rgb8();
    assert_eq!(decode(high), decode(split));
    let noise: Vec<_> = (0..10000).map(|i| triangular_noise(42, i)).collect();
    assert!(noise.iter().all(|v| (-1.0..=1.0).contains(v)));
    assert!(noise.iter().sum::<f32>().abs() / 10000.0 < 0.02);
    let pixel = [0.18, 0.18, 0.18, 1.0].map(f16::from_f32);
    let first: Vec<_> = (0..100)
        .map(|i| jpeg_pixel(pixel, [1.0; 3], Some(42), i))
        .collect();
    let second: Vec<_> = (0..100)
        .map(|i| jpeg_pixel(pixel, [1.0; 3], Some(43), i))
        .collect();
    assert_ne!(first, second);
    assert!(first.windows(2).any(|p| p[0] != p[1]));
    assert_eq!(jpeg_pixel([f16::NAN; 4], [1.0; 3], None, 0), [255; 3]);
}

#[test]
fn jpeg_rejects_invalid_options_metadata_and_bands_before_output() {
    let valid = source_exif(true, Some(6));
    let mut at_limit = valid.clone();
    at_limit.resize(65527, 0);
    let mut output = Vec::new();
    write_srgb8_jpeg(
        &mut output,
        1,
        1,
        Some(&at_limit),
        JpegOptions::default(),
        [Ok(vec![[f16::ONE; 4]])],
    )
    .unwrap();
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(output)).unwrap();
    assert_eq!(decoder.exif_metadata().unwrap().unwrap().len(), 65527);
    let mut oversized = at_limit;
    oversized.push(0);
    for (width, height, exif, quality) in [
        (0, 1, None, 90),
        (65536, 1, None, 90),
        (65535, 65535, None, 90),
        (1, 1, None, 0),
        (1, 1, None, 101),
        (1, 1, Some(&[0; 7][..]), 90),
        (1, 1, Some(oversized.as_slice()), 90),
    ] {
        let mut output = Vec::new();
        assert!(
            write_srgb8_jpeg(
                &mut output,
                width,
                height,
                exif,
                JpegOptions {
                    quality,
                    ..Default::default()
                },
                [Ok(vec![[f16::ONE; 4]])]
            )
            .is_err()
        );
        assert!(output.is_empty());
    }
    for bands in [
        vec![Ok(vec![])],
        vec![Ok(vec![[f16::ONE; 4]; 2])],
        vec![Err(anyhow::anyhow!("producer failed"))],
    ] {
        let mut output = Vec::new();
        assert!(write_srgb8_jpeg(&mut output, 1, 1, None, JpegOptions::default(), bands).is_err());
        assert!(output.is_empty());
    }
    let mut output = Vec::new();
    write_srgb8_jpeg(
        &mut output,
        1,
        1,
        Some(&[]),
        JpegOptions::default(),
        [Ok(vec![[f16::ONE; 4]])],
    )
    .unwrap();
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(output)).unwrap();
    assert!(decoder.exif_metadata().unwrap().is_none());
}
