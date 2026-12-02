//! TIFF: PNG parity, hidden color, validation, cancellation and I/O errors.
use super::*;

#[test]
fn tiff_matches_png_at_both_depths_across_bands_strips_and_seeds() {
    let (w, h) = (257, 1100);
    let pixels: Vec<_> = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / (w - 1) as f32;
            [
                x * 1.4 - 0.2,
                x * 0.3,
                0.17,
                [0.0, 0.25, 0.5, 1.0][i as usize % 4],
            ]
            .map(f16::from_f32)
        })
        .collect();
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let mut first_seed = None;
        for seed in [None, Some(0), Some(42)] {
            let mut png = Vec::new();
            write_srgb_png(
                &mut png,
                w,
                h,
                None,
                PngOptions {
                    bit_depth: match bit_depth {
                        BitDepth::Eight => BitDepth::Eight,
                        BitDepth::Sixteen => BitDepth::Sixteen,
                    },
                    dither_seed: seed,
                },
                [Ok(pixels.clone())],
            )
            .unwrap();
            let expected = image::load_from_memory(&png).unwrap();
            for band_size in [71, pixels.len()] {
                let mut output = Cursor::new(Vec::new());
                write_srgb_tiff(
                    &mut output,
                    w,
                    h,
                    TiffOptions {
                        bit_depth,
                        dither_seed: seed,
                    },
                    pixels.chunks(band_size).map(|p| Ok(p.to_vec())),
                )
                .unwrap();
                let bytes = output.into_inner();
                let mut tags = tiff::decoder::Decoder::new(Cursor::new(&bytes)).unwrap();
                assert_eq!(
                    tags.get_tag_u16_vec(tiff::tags::Tag::ExtraSamples).unwrap(),
                    [2]
                );
                assert_eq!(tags.get_tag_u32(tiff::tags::Tag::Orientation).unwrap(), 1);
                assert_eq!(tags.get_tag_u32(tiff::tags::Tag::Compression).unwrap(), 1);
                assert!(
                    tags.get_tag_u32_vec(tiff::tags::Tag::StripOffsets)
                        .unwrap()
                        .len()
                        > 1
                );
                let mut decoder =
                    image::codecs::tiff::TiffDecoder::new(Cursor::new(bytes)).unwrap();
                assert_eq!(decoder.dimensions(), (w, h));
                let icc = decoder.icc_profile().unwrap().unwrap();
                assert_eq!(
                    ColorProfile::new_from_slice(&icc).unwrap().color_space,
                    moxcms::DataColorSpace::Rgb
                );
                assert!(decoder.exif_metadata().unwrap().is_none());
                assert_eq!(
                    decoder.orientation().unwrap(),
                    image::metadata::Orientation::NoTransforms
                );
                let actual = image::DynamicImage::from_decoder(decoder).unwrap();
                assert_eq!(actual.color(), expected.color());
                assert_eq!(
                    actual.as_bytes(),
                    expected.as_bytes(),
                    "{bit_depth:?}, seed {seed:?}, band {band_size}"
                );
            }
            if let Some(ref first) = first_seed {
                match bit_depth {
                    BitDepth::Eight => assert_ne!(expected.as_bytes(), first),
                    BitDepth::Sixteen => assert_eq!(expected.as_bytes(), first),
                }
            } else {
                first_seed = Some(expected.as_bytes().to_vec());
            }
        }
    }
}

#[test]
fn tiff_preserves_hidden_color_and_alpha_and_clips_nonfinite_samples() {
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let pixels: Vec<_> = [
            [0.25, 0.25, 0.25, 0.0],
            [0.25, 0.25, 0.25, 0.5],
            [-1.0, -1.0, -1.0, -1.0],
            [2.0, 2.0, 2.0, 2.0],
            [f32::NAN; 4],
            [f32::INFINITY, 0.0, 0.0, f32::INFINITY],
        ]
        .map(|p| p.map(f16::from_f32))
        .to_vec();
        let mut output = Cursor::new(Vec::new());
        write_srgb_tiff(
            &mut output,
            6,
            1,
            TiffOptions {
                bit_depth,
                dither_seed: None,
            },
            [Ok(pixels)],
        )
        .unwrap();
        let image = image::load_from_memory(output.get_ref()).unwrap();
        let expected: Vec<u16> = match bit_depth {
            BitDepth::Eight => [
                [137, 137, 137, 0],
                [137, 137, 137, 128],
                [0; 4],
                [255; 4],
                [0; 4],
                [255, 0, 0, 255],
            ]
            .concat()
            .into_iter()
            .map(|v| v * 257)
            .collect(),
            BitDepth::Sixteen => [
                [35199, 35199, 35199, 0],
                [35199, 35199, 35199, 32768],
                [0; 4],
                [65535; 4],
                [0; 4],
                [65535, 0, 0, 65535],
            ]
            .concat(),
        };
        let actual = image.into_rgba16();
        for (a, e) in actual.as_raw().iter().zip(expected) {
            assert!(a.abs_diff(e) <= 1, "{bit_depth:?}: {a} vs {e}");
        }
    }
}

#[test]
fn tiff_rejects_invalid_dimensions_limits_and_pixel_streams() {
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let options = TiffOptions {
            bit_depth,
            ..Default::default()
        };
        let mut offset_output = Cursor::new(vec![99]);
        offset_output.set_position(1);
        let error = write_srgb_tiff(&mut offset_output, 1, 1, options, [Ok(vec![[f16::ONE; 4]])])
            .unwrap_err();
        assert!(error.to_string().contains("offset zero"));
        assert_eq!(offset_output.into_inner(), [99]);
        for (w, h) in [(0, 1), (1, 0), (u32::MAX, u32::MAX), (134217729, 1)] {
            let mut output = Cursor::new(Vec::new());
            let bands = std::iter::from_fn(|| -> Option<Result<Vec<[f16; 4]>>> {
                panic!("invalid dimensions must fail before requesting pixels")
            });
            assert!(write_srgb_tiff(&mut output, w, h, options, bands).is_err());
            assert!(output.get_ref().is_empty());
        }
        for (bands, message) in [
            (vec![Ok(vec![])], "Not enough pixels"),
            (vec![Ok(vec![[f16::ONE; 4]; 2])], "Too many pixels"),
            (
                vec![Ok(vec![[f16::ONE; 4]]), Ok(vec![[f16::ONE; 4]])],
                "Too many pixels",
            ),
            (
                vec![Err(anyhow::anyhow!("producer failed"))],
                "producer failed",
            ),
        ] {
            let error = write_srgb_tiff(Cursor::new(Vec::new()), 1, 1, options, bands).unwrap_err();
            assert!(error.to_string().contains(message), "{error:#}");
        }
        // Wider than the target strip: allocate and encode one scanline.
        let mut output = Cursor::new(Vec::new());
        write_srgb_tiff(
            &mut output,
            262145,
            1,
            options,
            [Ok(vec![[f16::ONE; 4]; 262145])],
        )
        .unwrap();
        let image = image::load_from_memory(output.get_ref())
            .unwrap()
            .into_rgba16();
        assert!(image.as_raw().iter().all(|v| *v == 65535));
    }
}

#[test]
fn tiff_cancellation_interrupts_conversion_and_finalization() {
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        for cancel_at in [1, 4, 8] {
            let mut checkpoints = 0;
            let mut consumed = false;
            let bands = std::iter::once_with(|| {
                consumed = true;
                Ok(vec![[f16::ONE; 4]; 256 * 64])
            });
            let mut output = Cursor::new(Vec::new());
            let error = write_srgb_tiff_cancellable(
                &mut output,
                256,
                64,
                TiffOptions {
                    bit_depth,
                    ..Default::default()
                },
                bands,
                || {
                    checkpoints += 1;
                    checkpoints >= cancel_at
                },
            )
            .unwrap_err();
            assert_eq!(error.to_string(), "Export cancelled");
            assert_eq!(checkpoints, cancel_at);
            if cancel_at == 1 {
                assert!(!consumed);
                assert!(output.get_ref().is_empty());
            }
        }
    }
}

#[test]
fn tiff_propagates_write_seek_finalization_and_flush_errors() {
    struct FailingOutput {
        inner: Cursor<Vec<u8>>,
        operation: &'static str,
    }
    impl Write for FailingOutput {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.operation == "write"
                || (self.operation == "finalization" && self.inner.position() > 1024)
            {
                Err(std::io::Error::other(self.operation))
            } else {
                self.inner.write(bytes)
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            if self.operation == "flush" {
                Err(std::io::Error::other("flush"))
            } else {
                Ok(())
            }
        }
    }
    impl Seek for FailingOutput {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            if self.operation == "seek" {
                Err(std::io::Error::other("seek"))
            } else {
                self.inner.seek(pos)
            }
        }
    }
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        for operation in ["write", "seek", "finalization", "flush"] {
            let error = write_srgb_tiff(
                FailingOutput {
                    inner: Cursor::new(Vec::new()),
                    operation,
                },
                17,
                9,
                TiffOptions {
                    bit_depth,
                    ..Default::default()
                },
                [Ok(vec![[f16::ONE; 4]; 17 * 9])],
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains(operation), "{error:#}");
        }
    }
}
