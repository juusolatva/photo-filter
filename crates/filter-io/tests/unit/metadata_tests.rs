use super::{ImageFormat, MAX_METADATA_BYTES, check, tiff_icc_profile};
use image::{ExtendedColorType, ImageEncoder};
use std::io::Cursor;

/// An image of one pixel, written by `encoder` after `prepare` sets metadata.
macro_rules! encode {
    ($encoder:expr, $prepare:expr) => {{
        let mut bytes = Cursor::new(Vec::new());
        let mut encoder = $encoder(&mut bytes);
        $prepare(&mut encoder);
        encoder
            .write_image(&[255, 0, 0], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        bytes.into_inner()
    }};
}
fn png_with_icc(size: usize) -> Vec<u8> {
    encode!(
        image::codecs::png::PngEncoder::new,
        |e: &mut image::codecs::png::PngEncoder<_>| { e.set_icc_profile(vec![0; size]).unwrap() }
    )
}
fn png_with_exif(size: usize) -> Vec<u8> {
    encode!(
        image::codecs::png::PngEncoder::new,
        |e: &mut image::codecs::png::PngEncoder<_>| { e.set_exif_metadata(vec![0; size]).unwrap() }
    )
}
fn tiff_with_icc(profile: Vec<u8>) -> Vec<u8> {
    encode!(
        image::codecs::tiff::TiffEncoder::new,
        |e: &mut image::codecs::tiff::TiffEncoder<_>| { e.set_icc_profile(profile).unwrap() }
    )
}

/// The start of a WebP with a chunk that declares `size` bytes but has none.
fn webp_declaring(kind: &[u8; 4], size: u32) -> Vec<u8> {
    let mut bytes = b"RIFF\xff\xff\xff\x7fWEBPVP8X\x0a\0\0\0".to_vec();
    // ICC and EXIF flags, then a 1x1 canvas.
    bytes.extend([0x28, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // An unknown chunk of odd length, to check the padding.
    bytes.extend(b"abcd\x01\0\0\0x\0");
    bytes.extend(kind);
    bytes.extend(size.to_le_bytes());
    bytes
}

fn check_bytes(bytes: Vec<u8>, format: ImageFormat) -> Result<(), String> {
    let mut input = Cursor::new(bytes);
    let result = check(&mut input, Some(format)).map_err(|e| e.to_string());
    if result.is_ok() {
        assert_eq!(input.position(), 0);
    }
    result
}

fn assert_limit(image: impl Fn(usize) -> Vec<u8>, format: ImageFormat, kind: &str) {
    check_bytes(image(MAX_METADATA_BYTES), format).unwrap();
    let error = check_bytes(image(MAX_METADATA_BYTES + 1), format).unwrap_err();
    assert_eq!(error, format!("{kind} metadata exceeds the 16 MiB limit"));
}

#[test]
fn png_and_webp_metadata_is_limited_before_decoding() {
    // The compressed profile is tiny; only its expanded size is over the limit.
    assert!(png_with_icc(MAX_METADATA_BYTES + 1).len() < 1 << 20);
    assert_limit(png_with_icc, ImageFormat::Png, "ICC");
    assert_limit(png_with_exif, ImageFormat::Png, "EXIF");
    for (chunk, kind) in [(b"ICCP", "ICC"), (b"EXIF", "EXIF")] {
        let webp = |size| webp_declaring(chunk, size as u32);
        assert_limit(webp, ImageFormat::WebP, kind);
        check_bytes(webp_declaring(chunk, u32::MAX), ImageFormat::WebP).unwrap_err();
    }
}

/// A PNG chunk, with a wrong checksum unless `intact`.
fn png_chunk(kind: &[u8; 4], data: &[u8], intact: bool) -> Vec<u8> {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    chunk.extend((crc.sum() ^ u32::from(!intact)).to_be_bytes());
    chunk
}

/// The check must look at the same profile as the decoder: the first one with a
/// correct checksum, under any name the decoder accepts.
#[test]
fn png_profile_check_agrees_with_the_decoder() {
    let bomb = {
        let png = png_with_icc(MAX_METADATA_BYTES + 1);
        let start = png.windows(4).position(|w| w == b"iCCP").unwrap();
        let length = u32::from_be_bytes(png[start - 4..start].try_into().unwrap()) as usize;
        let data = &png[start + 4..start + 4 + length];
        data[data.iter().position(|&b| b == 0).unwrap()..].to_vec()
    };
    let named = |name_bytes: usize| [vec![b'n'; name_bytes], bomb.clone()].concat();
    let plain = png_with_exif(1);
    let header_end = 8 + 25;
    let with_chunks = |chunks: &[Vec<u8>]| {
        [&plain[..header_end], &chunks.concat(), &plain[header_end..]].concat()
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.png");
    for (chunks, rejected) in [
        (vec![png_chunk(b"iCCP", &named(1), true)], true),
        (vec![png_chunk(b"iCCP", &named(80), true)], true),
        // Damaged profiles are skipped by the decoder and the check alike.
        (vec![png_chunk(b"iCCP", &named(1), false)], false),
        (
            vec![
                png_chunk(b"iCCP", b"damaged", false),
                png_chunk(b"iCCP", &named(1), true),
            ],
            true,
        ),
    ] {
        let png = with_chunks(&chunks);
        // What the decoder loads when nothing checks the size first.
        let decoder = image::codecs::png::PngDecoder::new(Cursor::new(&png)).unwrap();
        assert_eq!(profile_size(decoder) > MAX_METADATA_BYTES, rejected);
        assert_eq!(
            check_bytes(png.clone(), ImageFormat::Png).is_err(),
            rejected
        );
        std::fs::write(&path, png).unwrap();
        assert_eq!(crate::decode(&path).is_err(), rejected);
    }
}
fn profile_size(mut decoder: impl image::ImageDecoder) -> usize {
    decoder.icc_profile().unwrap().map_or(0, |p| p.len())
}

#[test]
fn decode_reports_oversized_profiles_in_every_format_that_can_hold_one() {
    let directory = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("bomb.png", png_with_icc(MAX_METADATA_BYTES + 1)),
        ("declared.webp", webp_declaring(b"ICCP", u32::MAX)),
        ("large.tiff", tiff_with_icc(vec![0; MAX_METADATA_BYTES + 1])),
    ] {
        let path = directory.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let error = crate::decode(&path).err().expect(name).to_string();
        assert!(error.contains("ICC metadata exceeds"), "{name}: {error}");
    }
}

#[test]
fn damaged_files_are_left_for_the_decoder_to_report() {
    let png = png_with_icc(100);
    for length in 0..png.len() {
        check_bytes(png[..length].to_vec(), ImageFormat::Png).unwrap();
    }
    let webp = webp_declaring(b"ICCP", 100);
    for length in 0..webp.len() {
        check_bytes(webp[..length].to_vec(), ImageFormat::WebP).unwrap();
    }
}

#[test]
fn large_tiff_profiles_are_read_whole() {
    // image drops a profile of this size without an error.
    let profile: Vec<u8> = (0..12 << 20).map(|i| (i % 251) as u8).collect();
    let mut input = Cursor::new(tiff_with_icc(profile.clone()));
    assert!(tiff_icc_profile(&mut input).unwrap() == Some(profile));
    assert_eq!(input.position(), 0);

    let mut input = Cursor::new(encode!(
        image::codecs::tiff::TiffEncoder::new,
        |_: &mut _| ()
    ));
    assert_eq!(tiff_icc_profile(&mut input).unwrap(), None);
}
