//! PNG: 8-bit quantization and dither, validation, cancellation and 16-bit
//! round trips.
use super::*;

#[test]
fn png8_preserves_straight_color_alpha_and_normalized_metadata() {
    let options = PngOptions {
        bit_depth: BitDepth::Eight,
        dither_seed: None,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rgba8.png");
    let pixels: Vec<_> = [0.0, 0.25, 0.5, 1.0]
        .into_iter()
        .map(|alpha| [0.25, 0.25, 0.25, alpha].map(f16::from_f32))
        .collect();
    for little_endian in [true, false] {
        for orientation in 1..=8 {
            let exif = source_exif(little_endian, Some(orientation));
            write_srgb_png(
                std::fs::File::create(&path).unwrap(),
                2,
                2,
                Some(&exif),
                options,
                [Ok(pixels.clone())],
            )
            .unwrap();
            let mut decoder =
                image::codecs::png::PngDecoder::new(Cursor::new(std::fs::read(&path).unwrap()))
                    .unwrap();
            assert_eq!(decoder.color_type(), image::ColorType::Rgba8);
            assert_eq!(decoder.dimensions(), (2, 2));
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
            let rgba = image::DynamicImage::from_decoder(decoder)
                .unwrap()
                .into_rgba8();
            for (actual, alpha) in rgba.pixels().zip([0, 64, 128, 255]) {
                assert_eq!(actual.0, [137, 137, 137, alpha]);
            }
            let reloaded = crate::decode(&path).unwrap();
            assert_eq!(
                reloaded.source_orientation,
                image::metadata::Orientation::NoTransforms
            );
            assert_eq!((reloaded.buffer.width(), reloaded.buffer.height()), (2, 2));
            assert_eq!(exif, source_exif(little_endian, Some(orientation)));
        }
    }
}

#[test]
fn png8_dither_is_seeded_band_independent_and_never_changes_alpha() {
    let pixels: Vec<_> = (0..131 * 67)
        .map(|i| [0.18, 0.18, 0.18, [0.0, 0.25, 0.5, 1.0][i % 4]].map(f16::from_f32))
        .collect();
    let options = PngOptions {
        bit_depth: BitDepth::Eight,
        dither_seed: Some(42),
    };
    let decode = |bytes: Vec<u8>| image::load_from_memory(&bytes).unwrap().into_rgba8();
    let first = decode(png_bytes(options, vec![Ok(pixels.clone())], 131, 67));
    let split = decode(png_bytes(
        options,
        pixels.chunks(71).map(|p| Ok(p.to_vec())).collect(),
        131,
        67,
    ));
    assert_eq!(first, split);
    let second = decode(png_bytes(
        PngOptions {
            dither_seed: Some(43),
            ..options
        },
        vec![Ok(pixels.clone())],
        131,
        67,
    ));
    assert_ne!(first, second);
    let plain = decode(png_bytes(
        PngOptions {
            dither_seed: None,
            ..options
        },
        vec![Ok(pixels.clone())],
        131,
        67,
    ));
    let expected = linear_to_srgb(pixels[0][0].to_f32()) * 255.0;
    let mut sum = 0.0;
    for (i, ((a, b), p)) in first
        .pixels()
        .zip(second.pixels())
        .zip(plain.pixels())
        .enumerate()
    {
        assert_eq!(a[3], [0, 64, 128, 255][i % 4]);
        assert_eq!(a[3], b[3]);
        assert_eq!(a[3], p[3]);
        assert_eq!(&p.0[..3], &[expected.round() as u8; 3]);
        for c in 0..3 {
            assert!((f32::from(a[c]) - expected).abs() <= 1.5);
            sum += f32::from(a[c]) - expected;
        }
    }
    assert!(sum.abs() / ((pixels.len() * 3) as f32) < 0.02);
    assert!(
        first
            .pixels()
            .any(|p| p.0[..3] != plain.get_pixel(0, 0).0[..3])
    );
    // At 16 bits all dither settings must produce identical decoded pixels.
    let decode16 = |seed| {
        image::load_from_memory(&png_bytes(
            PngOptions {
                bit_depth: BitDepth::Sixteen,
                dither_seed: seed,
            },
            vec![Ok(pixels.clone())],
            131,
            67,
        ))
        .unwrap()
        .into_rgba16()
    };
    assert_eq!(decode16(Some(42)), decode16(None));
}

#[test]
fn png8_and_webp_clip_endpoints_and_handle_nonfinite_samples_without_noise() {
    let pixels: Vec<_> = [
        ([-4.0, -4.0, -4.0, -1.0], [0, 0, 0, 0]),
        ([0.0, 0.0, 0.0, 0.0], [0, 0, 0, 0]),
        ([1.0, 1.0, 1.0, 1.0], [255; 4]),
        ([4.0, 4.0, 4.0, 2.0], [255; 4]),
        ([f32::NAN; 4], [0; 4]),
    ]
    .into_iter()
    .collect();
    let bytes = png_bytes(
        PngOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        },
        vec![Ok(pixels
            .iter()
            .map(|(p, _)| p.map(f16::from_f32))
            .collect())],
        pixels.len() as u32,
        1,
    );
    let mut webp = Vec::new();
    write_srgb8_webp(
        &mut webp,
        pixels.len() as u32,
        1,
        None,
        WebPOptions::default(),
        [Ok(pixels
            .iter()
            .map(|(p, _)| p.map(f16::from_f32))
            .collect())],
    )
    .unwrap();
    for encoded in [bytes, webp] {
        let rgba = image::load_from_memory(&encoded).unwrap().into_rgba8();
        for (actual, (_, expected)) in rgba.pixels().zip(&pixels) {
            assert_eq!(actual.0, *expected);
        }
    }
}

#[test]
fn png_options_reject_bad_metadata_dimensions_and_streams() {
    let oversized = vec![0; crate::MAX_METADATA_BYTES + 1];
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let options = PngOptions {
            bit_depth,
            ..Default::default()
        };
        for (w, h, exif) in [
            (0, 1, None),
            (1, 0, None),
            (1, 1, Some(&[0; 7][..])),
            (1, 1, Some(oversized.as_slice())),
        ] {
            let mut output = Vec::new();
            assert!(
                write_srgb_png(&mut output, w, h, exif, options, [Ok(vec![[f16::ONE; 4]])])
                    .is_err()
            );
            assert!(output.is_empty());
        }
        for bands in [
            vec![Ok(vec![])],
            vec![Ok(vec![[f16::ONE; 4]; 2])],
            vec![Err(anyhow::anyhow!("producer failed"))],
        ] {
            assert!(write_srgb_png(Vec::new(), 1, 1, None, options, bands).is_err());
        }
        let mut output = Vec::new();
        write_srgb_png(
            &mut output,
            1,
            1,
            Some(&[]),
            options,
            [Ok(vec![[f16::ONE; 4]])],
        )
        .unwrap();
        let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(output)).unwrap();
        assert!(decoder.exif_metadata().unwrap().is_none());
    }
}

#[test]
fn png_cancellation_interrupts_conversion_within_a_band() {
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let options = PngOptions {
            bit_depth,
            ..Default::default()
        };
        let mut checkpoints = 0;
        let mut output = Vec::new();
        let error = write_srgb_png_cancellable(
            &mut output,
            256,
            64,
            None,
            options,
            [Ok(vec![[f16::ONE; 4]; 256 * 64])],
            || {
                checkpoints += 1;
                checkpoints == 4
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Export cancelled");
        assert_eq!(checkpoints, 4);
        assert!(
            image::load_from_memory(&output).is_err(),
            "must not complete the PNG"
        );
        let mut output = Vec::new();
        let bands = std::iter::from_fn(|| -> Option<Result<Vec<[f16; 4]>>> {
            panic!("must not request pixels")
        });
        assert!(
            write_srgb_png_cancellable(&mut output, 1, 1, None, options, bands, || true).is_err()
        );
        assert!(output.is_empty());
    }
}

#[test]
fn png_roundtrip_preserves_depth_color_alpha_and_output_profile() {
    let pixel = [0.25, 0.25, 0.25, 0.5].map(f16::from_f32);
    let mut output = Vec::new();
    write_srgb_png(
        &mut output,
        3,
        2,
        None,
        PngOptions::default(),
        [Ok(vec![pixel; 3]), Ok(vec![pixel; 3])],
    )
    .unwrap();
    let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(&output)).unwrap();
    assert_eq!(decoder.dimensions(), (3, 2));
    assert_eq!(decoder.color_type(), image::ColorType::Rgba16);
    let icc = decoder.icc_profile().unwrap().unwrap();
    let actual_profile = ColorProfile::new_from_slice(&icc).unwrap();
    let mut expected_profile = ColorProfile::new_srgb();
    // Profile constructors stamp the current second. Verify the profile's
    // color definition without requiring two calls to share a clock tick.
    expected_profile.creation_date_time = actual_profile.creation_date_time;
    assert_eq!(icc, expected_profile.encode().unwrap());
    assert!(decoder.exif_metadata().unwrap().is_none());
    let rgba = image::DynamicImage::from_decoder(decoder)
        .unwrap()
        .into_rgba16();
    for p in rgba.pixels() {
        let expected = (linear_to_srgb(0.25) * 65535.0).round() as i32;
        for c in &p.0[..3] {
            assert!((i32::from(*c) - expected).abs() <= 1);
        }
        assert_eq!(p.0[3], 32768);
    }
}
#[test]
fn png_rejects_bad_stream_lengths_and_propagates_producer_errors() {
    assert!(write_srgb_png(Vec::new(), 1, 1, None, PngOptions::default(), [Ok(vec![])]).is_err());
    assert!(
        write_srgb_png(
            Vec::new(),
            1,
            1,
            None,
            PngOptions::default(),
            [Ok(vec![[f16::ONE; 4]; 2])]
        )
        .is_err()
    );
    let error = write_srgb_png(
        Vec::new(),
        1,
        1,
        None,
        PngOptions::default(),
        [Err(anyhow::anyhow!("cancelled"))],
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "cancelled");
}
