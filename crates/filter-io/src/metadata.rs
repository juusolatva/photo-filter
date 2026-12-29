//! Size checks for embedded ICC and EXIF data, made before a decoder loads it.
//!
//! The decoders copy or decompress whole metadata blocks and offer no limit of
//! their own: a small PNG can hold a profile that expands to hundreds of MiB,
//! and a WebP chunk is allocated at whatever size its header declares. A JPEG
//! needs no check: its EXIF is one segment (64 KiB) and its ICC profile at most
//! 254 of them, which is less than the limit.
use crate::MAX_METADATA_BYTES;
use anyhow::{Context, Result, ensure};
use image::ImageFormat;
use std::io::{self, BufRead, Read, Seek};
use tiff::tags::{Tag, Type};

const PNG_SIGNATURE_BYTES: i64 = 8;
const PNG_CRC_BYTES: i64 = 4;
/// Longest PNG profile name the decoder accepts, with the zero byte that ends
/// it. The specification allows one byte less.
const PNG_PROFILE_NAME_BYTES: usize = 81;

pub fn ensure_size(kind: &str, bytes: u64) -> Result<()> {
    ensure!(
        bytes <= MAX_METADATA_BYTES as u64,
        "{kind} metadata exceeds the 16 MiB limit"
    );
    Ok(())
}

/// Reject an image whose ICC or EXIF block is over the limit. Damaged files
/// pass, so that the decoder reports them. Leaves `input` at its start.
pub fn check<R: BufRead + Seek>(input: &mut R, format: Option<ImageFormat>) -> Result<()> {
    input.rewind()?;
    match format {
        Some(ImageFormat::Png) => check_png(input)?,
        Some(ImageFormat::WebP) => check_webp(input)?,
        _ => {}
    }
    input.rewind()?;
    Ok(())
}

/// Read exactly `N` bytes, or `None` at the end of the file.
fn read_array<const N: usize>(input: &mut impl Read) -> io::Result<Option<[u8; N]>> {
    let mut bytes = [0; N];
    match input.read_exact(&mut bytes) {
        Ok(()) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

/// The decoder reads metadata only from the chunks before the pixel data.
fn check_png(input: &mut (impl BufRead + Seek)) -> Result<()> {
    input.seek_relative(PNG_SIGNATURE_BYTES)?;
    let mut profile_seen = false;
    while let Some([l0, l1, l2, l3, kind @ ..]) = read_array::<8>(input)? {
        let length = u32::from_be_bytes([l0, l1, l2, l3]);
        match &kind {
            b"IDAT" | b"IEND" => break,
            b"eXIf" => ensure_size("EXIF", length.into())?,
            b"iCCP" if !profile_seen => {
                profile_seen = check_png_profile_chunk(input, length)?;
                continue;
            }
            _ => {}
        }
        input.seek_relative(i64::from(length) + PNG_CRC_BYTES)?;
    }
    Ok(())
}

/// Check the profile chunk whose data starts at `input`, and read past its
/// checksum. Returns whether the decoder uses this profile: it takes the first
/// one with a correct checksum.
fn check_png_profile_chunk(input: &mut impl BufRead, length: u32) -> Result<bool> {
    ensure_size("ICC", length.into())?;
    let mut chunk = Vec::new();
    input.take(length.into()).read_to_end(&mut chunk)?;
    let mut crc = flate2::Crc::new();
    crc.update(b"iCCP");
    crc.update(&chunk);
    let intact = read_array(input)? == Some(crc.sum().to_be_bytes());
    if intact {
        check_png_profile(&chunk)?;
    }
    Ok(intact)
}

/// Decompress a profile with the function the PNG decoder uses, so that both
/// agree on what a stream holds, but with the metadata limit.
fn check_png_profile(chunk: &[u8]) -> Result<()> {
    let name = &chunk[..chunk.len().min(PNG_PROFILE_NAME_BYTES)];
    let Some(end) = name.iter().position(|&byte| byte == 0) else {
        return Ok(());
    };
    // The compression method is one byte after the name.
    let stream = chunk.get(end + 2..).unwrap_or_default();
    if let Err(fdeflate::BoundedDecompressionError::OutputTooLarge { .. }) =
        fdeflate::decompress_to_vec_bounded(stream, MAX_METADATA_BYTES)
    {
        return ensure_size("ICC", u64::MAX);
    }
    Ok(())
}

fn check_webp(input: &mut (impl BufRead + Seek)) -> Result<()> {
    // "RIFF", the file size and "WEBP".
    input.seek_relative(12)?;
    while let Some([kind @ .., l0, l1, l2, l3]) = read_array::<8>(input)? {
        let length = u32::from_le_bytes([l0, l1, l2, l3]);
        match &kind {
            b"ICCP" => ensure_size("ICC", length.into())?,
            b"EXIF" => ensure_size("EXIF", length.into())?,
            _ => {}
        }
        // Chunks are padded to an even length.
        input.seek_relative(i64::from(length) + i64::from(length % 2))?;
    }
    Ok(())
}

/// The ICC profile of a TIFF. Its bytes are read directly because the decoder
/// expands each one into a much larger value, and `image` hides the error when
/// that takes too much memory, which would lose the profile without notice.
/// A profile that cannot be read is treated as missing, as `image` does.
pub fn tiff_icc_profile<R: Read + Seek>(input: &mut R) -> Result<Option<Vec<u8>>> {
    input.rewind()?;
    let mut decoder =
        tiff::decoder::Decoder::new(&mut *input).context("Unsupported or invalid image")?;
    let mut directory = decoder.image_ifd();
    let mut profile = None;
    if let Some(entry) = directory.find_entry(Tag::IccProfile)
        && matches!(entry.field_type(), Type::BYTE | Type::UNDEFINED)
    {
        ensure_size("ICC", entry.count())?;
        let mut bytes = vec![0; entry.count() as usize];
        if let Ok(Some(read)) = directory.find_tag_bytes(Tag::IccProfile, &mut bytes, 0)
            && read == bytes.len()
        {
            profile = Some(bytes);
        }
    }
    input.rewind()?;
    Ok(profile)
}

#[cfg(test)]
#[path = "../tests/unit/metadata_tests.rs"]
mod tests;
