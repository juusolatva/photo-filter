use super::{
    BitDepth, ColorProfile, JpegOptions, PngOptions, Result, Seek, TiffOptions, WebPOptions, Write,
    f16, jpeg_pixel, linear_to_srgb, srgb_to_linear, triangular_noise, write_srgb_png,
    write_srgb_png_cancellable, write_srgb_tiff, write_srgb_tiff_cancellable, write_srgb8_jpeg,
    write_srgb8_jpeg_cancellable, write_srgb8_webp, write_srgb8_webp_cancellable,
};
use image::ImageDecoder;
use std::io::Cursor;

#[path = "export_tests/jpeg_format.rs"]
mod jpeg_format;
#[path = "export_tests/png_format.rs"]
mod png_format;
#[path = "export_tests/tiff_format.rs"]
mod tiff_format;
#[path = "export_tests/webp_format.rs"]
mod webp_format;

// IFD0 contains an out-of-line camera Make and optionally Orientation.
// Keeping the Make before Orientation also exercises scanning unrelated tags.
fn source_exif(little_endian: bool, orientation: Option<u16>) -> Vec<u8> {
    let short = |v: u16| {
        if little_endian {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let long = |v: u32| {
        if little_endian {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let entries = if orientation.is_some() { 2 } else { 1 };
    let mut bytes = Vec::new();
    bytes.extend_from_slice(if little_endian { b"II" } else { b"MM" });
    bytes.extend_from_slice(&short(42));
    bytes.extend_from_slice(&long(8));
    bytes.extend_from_slice(&short(entries));
    bytes.extend_from_slice(&short(0x10f)); // Make, ASCII, six bytes including NUL.
    bytes.extend_from_slice(&short(2));
    bytes.extend_from_slice(&long(6));
    bytes.extend_from_slice(&long(8 + 2 + u32::from(entries) * 12 + 4));
    if let Some(orientation) = orientation {
        bytes.extend_from_slice(&short(0x112));
        bytes.extend_from_slice(&short(3));
        bytes.extend_from_slice(&long(1));
        bytes.extend_from_slice(&short(orientation));
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes.extend_from_slice(&long(0));
    bytes.extend_from_slice(b"Canon\0");
    bytes
}

fn png_bytes(
    options: PngOptions,
    bands: Vec<Result<Vec<[f16; 4]>>>,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let mut output = Vec::new();
    write_srgb_png(&mut output, width, height, None, options, bands).unwrap();
    output
}

#[test]
fn oriented_sources_export_and_reload_once_with_camera_metadata() {
    use image::{ImageEncoder, metadata::Orientation};
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("source");
    let output = directory.path().join("export.png");
    let pixels: Vec<u8> = [30, 65, 100, 135, 170, 205]
        .into_iter()
        .flat_map(|gray| [gray; 3])
        .collect();
    for little_endian in [true, false] {
        for orientation in 1..=8 {
            for format in [
                image::ImageFormat::Png,
                image::ImageFormat::Jpeg,
                image::ImageFormat::WebP,
            ] {
                let exif = source_exif(little_endian, Some(orientation));
                let file = std::fs::File::create(&input).unwrap();
                match format {
                    image::ImageFormat::Png => {
                        let mut encoder = image::codecs::png::PngEncoder::new(file);
                        encoder.set_exif_metadata(exif.clone()).unwrap();
                        encoder
                            .write_image(&pixels, 2, 3, image::ExtendedColorType::Rgb8)
                            .unwrap();
                    }
                    image::ImageFormat::Jpeg => {
                        let mut encoder =
                            image::codecs::jpeg::JpegEncoder::new_with_quality(file, 100);
                        encoder.set_exif_metadata(exif.clone()).unwrap();
                        encoder
                            .write_image(&pixels, 2, 3, image::ExtendedColorType::Rgb8)
                            .unwrap();
                    }
                    image::ImageFormat::WebP => {
                        let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(file);
                        encoder.set_exif_metadata(exif.clone()).unwrap();
                        encoder
                            .write_image(&pixels, 2, 3, image::ExtendedColorType::Rgb8)
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                let decoded = crate::decode(&input).unwrap();
                assert_eq!(
                    decoded.source_orientation,
                    Orientation::from_exif(orientation as u8).unwrap()
                );
                write_srgb_png(
                    std::fs::File::create(&output).unwrap(),
                    decoded.buffer.width(),
                    decoded.buffer.height(),
                    decoded.exif_bytes.as_deref(),
                    PngOptions::default(),
                    [Ok(decoded.buffer.pixels().to_vec())],
                )
                .unwrap();
                let reloaded = crate::decode(&output).unwrap();
                assert_eq!(reloaded.source_orientation, Orientation::NoTransforms);
                assert_eq!(reloaded.buffer.width(), decoded.buffer.width());
                assert_eq!(reloaded.buffer.height(), decoded.buffer.height());
                let mut expected = exif.clone();
                let _ = Orientation::remove_from_exif_chunk(&mut expected);
                assert_eq!(reloaded.exif_bytes.as_deref(), Some(expected.as_slice()));
                assert_eq!(decoded.exif_bytes.as_deref(), Some(exif.as_slice()));
                assert!(reloaded.icc_profile.is_some());
                let tiff_output = directory.path().join("oriented.tiff");
                write_srgb_tiff(
                    std::fs::File::create(&tiff_output).unwrap(),
                    decoded.buffer.width(),
                    decoded.buffer.height(),
                    TiffOptions::default(),
                    [Ok(decoded.buffer.pixels().to_vec())],
                )
                .unwrap();
                let tiff_reloaded = crate::decode(&tiff_output).unwrap();
                assert_eq!(tiff_reloaded.source_orientation, Orientation::NoTransforms);
                assert!(tiff_reloaded.exif_bytes.is_none());
                assert!(tiff_reloaded.icc_profile.is_some());
                assert_eq!(
                    image::open(&tiff_output).unwrap().into_rgba16(),
                    image::open(&output).unwrap().into_rgba16()
                );
                for (actual, expected) in
                    reloaded.buffer.pixels().iter().zip(decoded.buffer.pixels())
                {
                    for (a, e) in actual.iter().zip(expected) {
                        assert!(
                            (a.to_f32() - e.to_f32()).abs() < 0.002,
                            "{format:?}, orientation {orientation}: {actual:?} vs {expected:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn absent_or_unrecognized_orientation_is_preserved_and_metadata_is_bounded() {
    for exif in [source_exif(true, None), source_exif(false, Some(9))] {
        let mut output = Vec::new();
        write_srgb_png(
            &mut output,
            1,
            1,
            Some(&exif),
            PngOptions::default(),
            [Ok(vec![[f16::ONE; 4]])],
        )
        .unwrap();
        let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(output)).unwrap();
        assert_eq!(decoder.exif_metadata().unwrap(), Some(exif));
    }
    let mut output = Vec::new();
    let oversized = vec![0; crate::MAX_METADATA_BYTES + 1];
    let error = write_srgb_png(
        &mut output,
        1,
        1,
        Some(&oversized),
        PngOptions::default(),
        [Ok(vec![[f16::ONE; 4]])],
    )
    .unwrap_err();
    assert!(error.to_string().contains("EXIF metadata exceeds"));
    assert!(output.is_empty());
}

#[test]
fn empty_exif_is_omitted_and_malformed_exif_fails_before_writing() {
    let mut output = Vec::new();
    write_srgb_png(
        &mut output,
        1,
        1,
        Some(&[]),
        PngOptions::default(),
        [Ok(vec![[f16::ONE; 4]])],
    )
    .unwrap();
    let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(output)).unwrap();
    assert!(decoder.exif_metadata().unwrap().is_none());
    image::DynamicImage::from_decoder(decoder).unwrap();

    let valid = source_exif(true, Some(6));
    let mut bad_ifd_offset = valid.clone();
    bad_ifd_offset[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut bad_value_offset = valid.clone();
    bad_value_offset[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    for bytes in [
        vec![0; 7],
        valid[..20].to_vec(),
        bad_ifd_offset,
        bad_value_offset,
    ] {
        let mut output = Vec::new();
        let error = write_srgb_png(
            &mut output,
            1,
            1,
            Some(&bytes),
            PngOptions::default(),
            [Ok(vec![[f16::ONE; 4]])],
        )
        .unwrap_err();
        assert!(error.to_string().contains("Invalid source EXIF metadata"));
        assert!(
            output.is_empty(),
            "invalid EXIF must fail before PNG header writes"
        );
    }
}

#[test]
fn parallel_band_conversion_matches_serial_and_keeps_the_check_rate() {
    use super::{CHECK_PIXELS, GROUP_CHUNKS, convert_band, straight_srgb8_pixel};
    // Crosses a parallel group boundary and ends in a partial chunk.
    let count = CHECK_PIXELS * GROUP_CHUNKS + CHECK_PIXELS + 123;
    let band: Vec<[f16; 4]> = (0..count)
        .map(|i| {
            let x = (i % 997) as f32 / 996.0;
            [x, 1.0 - x, x * x, 0.75].map(f16::from_f32)
        })
        .collect();
    let first = 10_000_u64;
    let serial: Vec<[u8; 4]> = band
        .iter()
        .enumerate()
        .map(|(i, &p)| straight_srgb8_pixel(p, Some(7), first + i as u64))
        .collect();
    let mut checks = 0;
    let mut parallel = Vec::new();
    convert_band(
        &band,
        first,
        &mut || {
            checks += 1;
            false
        },
        |p, index| straight_srgb8_pixel(p, Some(7), index),
        |pixels, _| {
            parallel.extend_from_slice(pixels);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(parallel, serial, "dithered output is identical");
    assert_eq!(checks, count.div_ceil(CHECK_PIXELS), "one check per chunk");
    // Cancelling inside the second group stops before converting it.
    let mut checks = 0;
    let mut emitted = 0;
    let error = convert_band(
        &band,
        first,
        &mut || {
            checks += 1;
            checks > GROUP_CHUNKS
        },
        |p, index| straight_srgb8_pixel(p, None, index),
        |pixels, _| {
            emitted += pixels.len();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(crate::is_cancelled(&error));
    assert_eq!(emitted, CHECK_PIXELS * GROUP_CHUNKS, "only the first group");
}
