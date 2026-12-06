use anyhow::{Context, Result, ensure};
use filter_core::color::{linear_to_srgb, rec2020_to_linear_srgb, srgb_to_linear};
use half::f16;
use image::ImageEncoder;
use moxcms::ColorProfile;
use std::{
    borrow::Cow,
    io::{Seek, Write},
};

/// PNG and TIFF channel depth. Both modes preserve straight alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitDepth {
    Eight,
    #[default]
    Sixteen,
}

/// Uncompressed TIFF settings. Dithering affects only 8-bit RGB, never alpha.
#[derive(Clone, Copy, Debug)]
pub struct TiffOptions {
    pub bit_depth: BitDepth,
    pub dither_seed: Option<u64>,
}

impl Default for TiffOptions {
    fn default() -> Self {
        Self {
            bit_depth: BitDepth::Sixteen,
            dither_seed: Some(0),
        }
    }
}

/// Stream oriented straight linear Rec.2020 bands as uncompressed sRGB TIFF.
/// Embeds output ICC and marks alpha as unassociated. Source EXIF is omitted.
/// Pixel payload is limited to 512 MiB. Conversion buffers target 1 MiB strips
/// (or one wider scanline), in addition to the current input band. Sixteen-bit
/// output is undithered. Caller owns atomic publication; output must be seekable
/// and positioned at offset zero.
pub fn write_srgb_tiff(
    output: impl Write + Seek,
    width: u32,
    height: u32,
    options: TiffOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
) -> Result<()> {
    write_srgb_tiff_cancellable(output, width, height, options, bands, || false)
}

/// Like [`write_srgb_tiff`], checking cancellation before output, between bands,
/// at most every 4096 converted pixels, before strip writes and finalization.
/// Caller must also check output writes/seeks and publication for cancellation.
pub fn write_srgb_tiff_cancellable(
    mut output: impl Write + Seek,
    width: u32,
    height: u32,
    options: TiffOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    ensure!(!is_cancelled(), filter_core::Cancelled);
    ensure!(width > 0 && height > 0, "Invalid TIFF dimensions");
    let bytes_per_pixel = match options.bit_depth {
        BitDepth::Eight => 4_u64,
        BitDepth::Sixteen => 8,
    };
    ensure!(
        (u64::from(width) * u64::from(height))
            .checked_mul(bytes_per_pixel)
            .is_some_and(|bytes| bytes <= 512 * 1024 * 1024),
        "TIFF pixel payload exceeds the 512 MiB limit"
    );
    let rows_per_strip = (1024 * 1024 / (u64::from(width) * bytes_per_pixel))
        .max(1)
        .min(u64::from(height)) as u32;
    ensure!(
        output.stream_position()? == 0,
        "TIFF output must start at offset zero"
    );
    match options.bit_depth {
        BitDepth::Eight => write_tiff_strips::<tiff::encoder::colortype::RGB8>(
            &mut output,
            (width, height),
            rows_per_strip,
            bands,
            &mut is_cancelled,
            |pixel, index| straight_srgb8_pixel(pixel, options.dither_seed, index),
        )?,
        BitDepth::Sixteen => write_tiff_strips::<tiff::encoder::colortype::RGB16>(
            &mut output,
            (width, height),
            rows_per_strip,
            bands,
            &mut is_cancelled,
            |pixel, _| straight_srgb16_pixel(pixel),
        )?,
    }
    output.flush()?;
    Ok(())
}

fn write_tiff_strips<C: tiff::encoder::colortype::ColorType>(
    output: &mut (impl Write + Seek),
    (width, height): (u32, u32),
    rows_per_strip: u32,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    is_cancelled: &mut impl FnMut() -> bool,
    convert: impl Fn([f16; 4], u64) -> [C::Inner; 4] + Sync,
) -> Result<()>
where
    [C::Inner]: tiff::encoder::TiffValue,
    C::Inner: Send + Copy,
{
    // RGB + an explicit extra sample avoids ambiguous alpha interpretation.
    let icc = ColorProfile::new_srgb().encode()?;
    let mut strip = Vec::new();
    strip
        .try_reserve_exact(width as usize * rows_per_strip as usize * 4)
        .context("Could not allocate TIFF strip buffer")?;
    let mut encoder = tiff::encoder::TiffEncoder::new(output)?;
    let mut image = encoder.new_image::<C>(width, height)?;
    image.extra_samples(&[tiff::tags::ExtraSamples::UnassociatedAlpha])?;
    image.rows_per_strip(rows_per_strip)?;
    image
        .encoder()
        .write_tag(tiff::tags::Tag::IccProfile, icc.as_slice())?;
    image
        .encoder()
        .write_tag(tiff::tags::Tag::Orientation, 1_u16)?;
    let mut strip_samples = image.next_strip_sample_count();
    let mut check = BandCheck::new("TIFF", (width, height), is_cancelled);
    check.for_each(bands, |band, first, is_cancelled| {
        convert_band(
            band,
            first,
            is_cancelled,
            &convert,
            |pixels, is_cancelled| {
                for pixel in pixels {
                    strip.extend_from_slice(pixel);
                    if strip.len() as u64 == strip_samples {
                        ensure!(!is_cancelled(), filter_core::Cancelled);
                        image.write_strip(&strip)?;
                        strip.clear();
                        strip_samples = image.next_strip_sample_count();
                    }
                }
                Ok(())
            },
        )
    })?;
    image.finish()?;
    Ok(())
}

/// Big-endian 16-bit sRGB samples, as PNG stores them.
fn srgb16_be(pixel: [f16; 4]) -> [u8; 8] {
    let mut bytes = [0; 8];
    for (c, channel) in straight_srgb16_pixel(pixel).into_iter().enumerate() {
        bytes[c * 2..c * 2 + 2].copy_from_slice(&channel.to_be_bytes());
    }
    bytes
}

fn straight_srgb16_pixel(pixel: [f16; 4]) -> [u16; 4] {
    let [r, g, b, a] = pixel.map(f16::to_f32);
    let rgb = rec2020_to_linear_srgb([r, g, b]).map(|c| linear_to_srgb(c).clamp(0.0, 1.0));
    [rgb[0], rgb[1], rgb[2], a.clamp(0.0, 1.0)].map(|channel| (channel * 65535.0).round() as u16)
}

/// JPEG options. Background channels are encoded sRGB; compositing uses linear light.
#[derive(Clone, Copy, Debug)]
pub struct JpegOptions {
    pub quality: u8,
    pub background: [u8; 3],
    /// Seeded triangular noise, in units of one 8-bit step. None disables dithering.
    pub dither_seed: Option<u64>,
}

impl Default for JpegOptions {
    fn default() -> Self {
        Self {
            quality: 90,
            background: [255; 3],
            dither_seed: Some(0),
        }
    }
}

/// PNG output settings. Dithering affects only 8-bit RGB, never alpha.
#[derive(Clone, Copy, Debug)]
pub struct PngOptions {
    pub bit_depth: BitDepth,
    pub dither_seed: Option<u64>,
}

impl Default for PngOptions {
    fn default() -> Self {
        Self {
            bit_depth: BitDepth::Sixteen,
            dither_seed: Some(0),
        }
    }
}

/// Lossless WebP settings. Dithering affects 8-bit RGB, never straight alpha.
#[derive(Clone, Copy, Debug)]
pub struct WebPOptions {
    pub dither_seed: Option<u64>,
}

impl Default for WebPOptions {
    fn default() -> Self {
        Self {
            dither_seed: Some(0),
        }
    }
}

/// Encode oriented straight linear Rec.2020 bands as lossless 8-bit sRGB WebP.
/// Losslessness applies after output color conversion and quantization. Embeds
/// sRGB ICC and validated, orientation-normalized EXIF (at most 16 MiB).
/// Dimensions must be 1..=16384. Uses a fallibly allocated RGBA8 buffer capped
/// at 512 MiB, plus the current band and the encoder's internal buffers.
/// Caller owns atomic publication and cancellation of output writes.
pub fn write_srgb8_webp(
    output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: WebPOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
) -> Result<()> {
    write_srgb8_webp_cancellable(output, width, height, exif, options, bands, || false)
}

/// Like [`write_srgb8_webp`], checking cancellation before allocation, between
/// bands, at most every 4096 converted pixels, and before encoding. The encoder
/// compresses the entire frame internally before its first output write; that
/// pass cannot be interrupted. Caller must check writes and publication too.
pub fn write_srgb8_webp_cancellable(
    mut output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: WebPOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    ensure!(!is_cancelled(), filter_core::Cancelled);
    ensure!(
        (1..=16384).contains(&width) && (1..=16384).contains(&height),
        "WebP dimensions must be between 1 and 16384"
    );
    let count = u64::from(width) * u64::from(height);
    ensure!(
        count * 4 <= 512 * 1024 * 1024,
        "WebP RGBA buffer exceeds the 512 MiB limit"
    );
    let exif = normalized_exif(exif, crate::MAX_METADATA_BYTES)?;
    let rgba = buffer_bands::<4, _>(
        BandCheck::new("WebP", (width, height), &mut is_cancelled),
        bands,
        "Could not allocate WebP RGBA buffer",
        |pixel, index| straight_srgb8_pixel(pixel, options.dither_seed, index),
    )?;
    let frame = Frame8 {
        bytes: rgba,
        width,
        height,
        color: image::ExtendedColorType::Rgba8,
    };
    frame.encode(
        image::codecs::webp::WebPEncoder::new_lossless(&mut output),
        exif,
    )?;
    output.flush()?;
    Ok(())
}

fn straight_srgb8_pixel(pixel: [f16; 4], seed: Option<u64>, index: u64) -> [u8; 4] {
    let [r, g, b, a] = pixel.map(f16::to_f32);
    let rgb = rec2020_to_linear_srgb([r, g, b]);
    let mut output = [0; 4];
    for c in 0..3 {
        output[c] = quantize_srgb8_channel(
            linear_to_srgb(rgb[c]).clamp(0.0, 1.0) * 255.0,
            seed,
            index * 3 + c as u64,
        );
    }
    output[3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    output
}

fn normalized_exif(exif: Option<&[u8]>, limit: usize) -> Result<Option<Vec<u8>>> {
    ensure!(
        exif.is_none_or(|bytes| bytes.len() <= limit),
        "EXIF metadata exceeds the export limit ({limit} bytes)"
    );
    exif.filter(|bytes| !bytes.is_empty())
        .map(|bytes| {
            exif::Reader::new()
                .read_raw(bytes.to_vec())
                .context("Invalid source EXIF metadata")?;
            let mut bytes = bytes.to_vec();
            let _ = image::metadata::Orientation::remove_from_exif_chunk(&mut bytes);
            Ok(bytes)
        })
        .transpose()
}

/// Encode oriented straight linear Rec.2020 bands as an 8-bit sRGB JPEG.
/// Retains validated EXIF, normalizes orientation and embeds an output sRGB ICC.
/// Uses an RGB8 CPU buffer (3 bytes/pixel, capped at 512 MiB), plus the current band.
/// JPEG's APP1 segment permits at most 65527 raw EXIF bytes; larger EXIF fails.
/// Caller owns cancellation of encoding writes and atomic file publication.
pub fn write_srgb8_jpeg(
    output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: JpegOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
) -> Result<()> {
    write_srgb8_jpeg_cancellable(output, width, height, exif, options, bands, || false)
}

/// Like [`write_srgb8_jpeg`], checking cancellation before allocation, between
/// bands, at most every 4096 converted pixels, and before encoding. The caller
/// must also check cancellation on output writes to interrupt the JPEG encoder.
pub fn write_srgb8_jpeg_cancellable(
    mut output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: JpegOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    ensure!(!is_cancelled(), filter_core::Cancelled);
    ensure!(
        (1..=65535).contains(&width) && (1..=65535).contains(&height),
        "JPEG dimensions must be between 1 and 65535"
    );
    ensure!(
        (1..=100).contains(&options.quality),
        "JPEG quality must be between 1 and 100"
    );
    let exif = normalized_exif(exif, 65527)?;
    let count = u64::from(width) * u64::from(height);
    ensure!(
        count * 3 <= 512 * 1024 * 1024,
        "JPEG RGB buffer exceeds the 512 MiB limit"
    );
    let background = options
        .background
        .map(|c| srgb_to_linear(f32::from(c) / 255.0));
    let rgb = buffer_bands::<3, _>(
        BandCheck::new("JPEG", (width, height), &mut is_cancelled),
        bands,
        "Could not allocate JPEG RGB buffer",
        |pixel, index| jpeg_pixel(pixel, background, options.dither_seed, index),
    )?;
    let frame = Frame8 {
        bytes: rgb,
        width,
        height,
        color: image::ExtendedColorType::Rgb8,
    };
    frame.encode(
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, options.quality),
        exif,
    )?;
    output.flush()?;
    Ok(())
}

fn jpeg_pixel(
    pixel: [f16; 4],
    background: [f32; 3],
    dither_seed: Option<u64>,
    index: u64,
) -> [u8; 3] {
    let [r, g, b, a] = pixel.map(f16::to_f32);
    let alpha = if a.is_finite() {
        a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rgb = rec2020_to_linear_srgb([r, g, b]);
    std::array::from_fn(|c| {
        let background = background[c];
        // Ignore hidden color entirely at zero alpha, including non-finite RGB.
        let linear = if alpha == 0.0 {
            background
        } else {
            rgb[c] * alpha + background * (1.0 - alpha)
        };
        let value = linear_to_srgb(linear).clamp(0.0, 1.0) * 255.0;
        quantize_srgb8_channel(value, dither_seed, index * 3 + c as u64)
    })
}

fn quantize_srgb8_channel(value: f32, dither_seed: Option<u64>, sample: u64) -> u8 {
    let nearest = value.round();
    // Preserve representable levels, including black/white and clipped values.
    // Allow small transfer/matrix rounding error (less than 0.0001 of a code step).
    if (value - nearest).abs() <= 0.0001 {
        return nearest as u8;
    }
    let noise = dither_seed.map_or(0.0, |seed| triangular_noise(seed, sample));
    (value + noise).round().clamp(0.0, 255.0) as u8
}

fn triangular_noise(seed: u64, sample: u64) -> f32 {
    // SplitMix64 finalizer: two independent uniforms yield triangular [-1, 1] noise.
    let uniform = |offset| {
        let mut v = seed.wrapping_add(
            sample
                .wrapping_mul(2)
                .wrapping_add(offset)
                .wrapping_mul(0x9e3779b97f4a7c15),
        );
        v = (v ^ (v >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        v = (v ^ (v >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((v ^ (v >> 31)) >> 40) as f32 / 16777216.0
    };
    uniform(0) - uniform(1)
}

/// Stream already oriented straight linear Rec.2020 bands to RGBA sRGB PNG.
/// Embeds sRGB ICC and validated, orientation-normalized EXIF. Eight-bit RGB
/// optionally uses seeded triangular dithering; alpha is rounded without noise.
/// Sixteen-bit output never dithers. Caller owns atomic file publication.
pub fn write_srgb_png(
    output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: PngOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
) -> Result<()> {
    write_srgb_png_cancellable(output, width, height, exif, options, bands, || false)
}

/// Like [`write_srgb_png`], checking cancellation before writing the header,
/// between bands and at most every 4096 converted pixels. The caller must also
/// check output writes to interrupt compression and finalization.
pub fn write_srgb_png_cancellable(
    output: impl Write,
    width: u32,
    height: u32,
    exif: Option<&[u8]>,
    options: PngOptions,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    ensure!(!is_cancelled(), filter_core::Cancelled);
    ensure!(width > 0 && height > 0, "Invalid PNG dimensions");
    let exif = normalized_exif(exif, crate::MAX_METADATA_BYTES)?;
    let mut info = png::Info::with_size(width, height);
    info.color_type = png::ColorType::Rgba;
    info.bit_depth = match options.bit_depth {
        BitDepth::Eight => png::BitDepth::Eight,
        BitDepth::Sixteen => png::BitDepth::Sixteen,
    };
    info.icc_profile = Some(Cow::Owned(ColorProfile::new_srgb().encode()?));
    info.exif_metadata = exif.map(Cow::Owned);
    let mut writer = png::Encoder::with_info(output, info)
        .and_then(png::Encoder::write_header)
        .map_err(png_error)?;
    {
        let mut stream = writer.stream_writer().map_err(png_error)?;
        let mut check = BandCheck::new("PNG", (width, height), &mut is_cancelled);
        check.for_each(bands, |band, first, is_cancelled| match options.bit_depth {
            BitDepth::Eight => convert_band(
                band,
                first,
                is_cancelled,
                |pixel, index| straight_srgb8_pixel(pixel, options.dither_seed, index),
                |pixels, _| write_pixels(&mut stream, pixels),
            ),
            BitDepth::Sixteen => convert_band(
                band,
                first,
                is_cancelled,
                |pixel, _| srgb16_be(pixel),
                |pixels, _| write_pixels(&mut stream, pixels),
            ),
        })?;
        stream.finish().map_err(png_error)?;
    }
    // Explicit finish propagates final IEND and flush errors (Drop cannot do that).
    writer.finish().map_err(png_error)?;
    Ok(())
}

/// image 0.25's `ImageError::IoError` reports the I/O error's own source
/// rather than the I/O error, dropping a writer's [`filter_core::Cancelled`]
/// from `anyhow`'s chain; unwrap it. Messages are unchanged.
fn image_error(error: image::ImageError) -> anyhow::Error {
    match error {
        image::ImageError::IoError(error) => error.into(),
        other => other.into(),
    }
}
/// Checks that bands supply exactly the pixels of the image dimensions, and
/// cancellation before each band and once more after the last.
struct BandCheck<'f, F> {
    format: &'static str,
    count: u64,
    is_cancelled: &'f mut F,
}
impl<'f, F: FnMut() -> bool> BandCheck<'f, F> {
    /// `format` names the encoder in error messages.
    fn new(format: &'static str, (width, height): (u32, u32), is_cancelled: &'f mut F) -> Self {
        Self {
            format,
            count: u64::from(width) * u64::from(height),
            is_cancelled,
        }
    }
    /// Pass each band to `each` with the global index of its first pixel.
    fn for_each(
        &mut self,
        bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
        mut each: impl FnMut(&[[f16; 4]], u64, &mut F) -> Result<()>,
    ) -> Result<()> {
        let format = self.format;
        let mut index = 0;
        for band in bands {
            ensure!(!(self.is_cancelled)(), filter_core::Cancelled);
            let band = band?;
            ensure!(
                band.len() as u64 <= self.count - index,
                "Too many pixels for {format} dimensions"
            );
            each(&band, index, self.is_cancelled)?;
            index += band.len() as u64;
        }
        ensure!(
            index == self.count,
            "Not enough pixels for {format} dimensions"
        );
        ensure!(!(self.is_cancelled)(), filter_core::Cancelled);
        Ok(())
    }
}

/// Convert every band into one fallibly allocated buffer of `N`-byte pixels.
fn buffer_bands<const N: usize, F: FnMut() -> bool>(
    mut check: BandCheck<'_, F>,
    bands: impl IntoIterator<Item = Result<Vec<[f16; 4]>>>,
    allocation_error: &'static str,
    convert: impl Fn([f16; 4], u64) -> [u8; N] + Sync,
) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(check.count as usize * N)
        .context(allocation_error)?;
    check.for_each(bands, |band, first, is_cancelled| {
        convert_band(band, first, is_cancelled, &convert, |pixels, _| {
            buffer.extend_from_slice(pixels.as_flattened());
            Ok(())
        })
    })?;
    Ok(buffer)
}

/// A whole 8-bit sRGB frame, converted before encoding (JPEG and WebP).
struct Frame8 {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    color: image::ExtendedColorType,
}
impl Frame8 {
    /// Embed sRGB ICC and `exif`, then encode the frame.
    fn encode(self, mut encoder: impl ImageEncoder, exif: Option<Vec<u8>>) -> Result<()> {
        encoder.set_icc_profile(ColorProfile::new_srgb().encode()?)?;
        if let Some(exif) = exif {
            encoder.set_exif_metadata(exif)?;
        }
        encoder
            .write_image(&self.bytes, self.width, self.height, self.color)
            .map_err(image_error)
    }
}

/// Write converted pixel bytes in order.
fn write_pixels<const N: usize>(output: &mut impl Write, pixels: &[[u8; N]]) -> Result<()> {
    output.write_all(pixels.as_flattened())?;
    Ok(())
}

/// Pixels converted per cancellation check.
const CHECK_PIXELS: usize = 4096;
/// Chunks converted in parallel between hand-offs to the encoder (128 Ki
/// pixels): bounds both the converted-pixel buffer and how long a cancellation
/// requested mid-group waits.
const GROUP_CHUNKS: usize = 32;

/// Convert `band`, whose first pixel has global index `first`, and pass the
/// results to `emit` in order. Cancellation is checked once per 4096-pixel
/// chunk, in order, before each group of chunks is converted in parallel, so
/// the check rate is unchanged and a cancellation stops within a band.
/// `convert` depends only on the pixel and its index (dithering is seeded by
/// index), so output is identical to serial conversion.
fn convert_band<T: Send, F: FnMut() -> bool>(
    band: &[[f16; 4]],
    first: u64,
    is_cancelled: &mut F,
    convert: impl Fn([f16; 4], u64) -> T + Sync,
    mut emit: impl FnMut(&[T], &mut F) -> Result<()>,
) -> Result<()> {
    use rayon::prelude::*;
    let mut converted = Vec::new();
    let group_pixels = CHECK_PIXELS * GROUP_CHUNKS;
    for (g, group) in band.chunks(group_pixels).enumerate() {
        for _ in group.chunks(CHECK_PIXELS) {
            ensure!(!is_cancelled(), filter_core::Cancelled);
        }
        let start = first + (g * group_pixels) as u64;
        group
            .par_iter()
            .enumerate()
            .map(|(i, &pixel)| convert(pixel, start + i as u64))
            .collect_into_vec(&mut converted);
        emit(&converted, is_cancelled)?;
    }
    Ok(())
}

/// png 0.18 exposes an I/O error only through the deprecated `cause`, which
/// hides it from `anyhow`'s source chain; unwrap it so a writer's
/// [`filter_core::Cancelled`] stays detectable. Messages are unchanged.
fn png_error(error: png::EncodingError) -> anyhow::Error {
    match error {
        png::EncodingError::IoError(error) => error.into(),
        other => other.into(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/export_tests.rs"]
mod tests;
