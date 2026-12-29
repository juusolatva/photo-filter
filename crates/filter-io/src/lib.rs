//! Image and preset file I/O, independent of GPU and GUI.
use anyhow::{Context, Result, ensure};
use filter_core::ImageBuffer;
use half::f16;
use image::{ImageDecoder, ImageReader, metadata::Orientation};
use moxcms::{ColorProfile, DataColorSpace, Layout, ToneReprCurve, TransformOptions};
use rayon::prelude::*;
use std::path::Path;

mod export;
pub mod file;
pub mod lut;
mod metadata;
pub mod preset;
pub mod resize;
mod write;
pub use export::{
    BitDepth, JpegOptions, PngOptions, TiffOptions, WebPOptions, write_srgb_png,
    write_srgb_png_cancellable, write_srgb_tiff, write_srgb_tiff_cancellable, write_srgb8_jpeg,
    write_srgb8_jpeg_cancellable, write_srgb8_webp, write_srgb8_webp_cancellable,
};
pub use resize::{ExportResize, ResizeBands};
pub use write::{CancelWriter, ExportFormat, is_cancelled, publish, write_export};

pub struct DecodedImage {
    pub buffer: ImageBuffer,
    /// Decode caveats to show the user (for example, a LUT-based ICC profile
    /// whose conversion may clamp extended-range values). Empty when none.
    pub warnings: Vec<String>,
    pub source_orientation: Orientation,
    pub icc_profile: Option<Vec<u8>>,
    pub exif_bytes: Option<Vec<u8>>,
}

/// A conservative 2 GiB peak working budget (source decode, float conversion, CMS and f16 storage).
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PIXELS: u64 = (2 * 1024 * 1024 * 1024 - 2 * MAX_METADATA_BYTES as u64) / 48;

/// A decoder that has read the image headers, and the profile found there.
struct OpenImage {
    decoder: Box<dyn ImageDecoder>,
    icc_profile: Option<Vec<u8>>,
}

/// Open `path` with the decoder for its detected format and read its ICC
/// profile. No pixels are decoded, and no ICC or EXIF block over the metadata
/// limit is loaded.
fn open_decoder(path: &Path) -> Result<OpenImage> {
    let file = file::open_bounded(
        path,
        "image",
        MAX_FILE_BYTES,
        "Input file exceeds the initial 512 MiB limit",
    )?;
    let reader = ImageReader::new(std::io::BufReader::new(file)).with_guessed_format()?;
    let format = reader.format();
    let mut input = reader.into_inner();
    metadata::check(&mut input, format)?;
    // image's TIFF set_limits caps tag allocations at the pixel buffer size;
    // on small images that silently hides larger ICC profiles. Read metadata
    // with the TIFF decoder's initial limits, then `decode` applies pixel limits.
    if format == Some(image::ImageFormat::Tiff) {
        let icc_profile = metadata::tiff_icc_profile(&mut input)?;
        let decoder =
            image::codecs::tiff::TiffDecoder::new(input).context("Unsupported or invalid image")?;
        return Ok(OpenImage {
            decoder: Box::new(decoder),
            icc_profile,
        });
    }
    // Pixel decoding also uses ImageReader's default 512 MiB allocation limit.
    // This is a working-set estimate, not an OS-enforced RSS limit.
    let mut decoder = ImageReader::new(input)
        .with_guessed_format()?
        .into_decoder()
        .context("Unsupported or invalid image")?;
    let icc_profile = decoder.icc_profile()?;
    Ok(OpenImage {
        decoder: Box::new(decoder),
        icc_profile,
    })
}

pub fn decode(path: &Path) -> Result<DecodedImage> {
    let OpenImage {
        mut decoder,
        icc_profile,
    } = open_decoder(path)?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS,
        "Image exceeds the initial 2 GiB working-memory budget (maximum {MAX_PIXELS} pixels)"
    );
    let exif_bytes = decoder.exif_metadata()?;
    // `open_decoder` checked the file; this holds the decoders to the same limit.
    for (kind, block) in [("ICC", &icc_profile), ("EXIF", &exif_bytes)] {
        metadata::ensure_size(kind, block.as_ref().map_or(0, Vec::len) as u64)?;
    }
    let source_orientation = decoder.orientation()?;
    decoder.set_limits(image::Limits::default())?;
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(source_orientation);
    let rgba = image.into_rgba32f();
    let source = match &icc_profile {
        Some(bytes) => {
            ColorProfile::new_from_slice(bytes).context("Invalid embedded ICC profile")?
        }
        None => ColorProfile::new_srgb(),
    };
    let mut warnings = Vec::new();
    let lut_profile = [
        &source.lut_a_to_b_perceptual,
        &source.lut_a_to_b_colorimetric,
        &source.lut_a_to_b_saturation,
    ]
    .iter()
    .any(|lut| lut.is_some());
    if lut_profile {
        warnings.push("ICC LUT profile: color conversion may clamp extended-range values".into());
    }
    let pixels = convert_to_working(rgba.as_raw(), &source)?;
    Ok(DecodedImage {
        buffer: ImageBuffer::new(rgba.width(), rgba.height(), pixels)?,
        warnings,
        source_orientation,
        icc_profile,
        exif_bytes,
    })
}

fn convert_to_working(rgba: &[f32], source: &ColorProfile) -> Result<Vec<[f16; 4]>> {
    let mut destination = ColorProfile::new_bt2020();
    let linear = ToneReprCurve::Parametric(vec![1.0]);
    destination.red_trc = Some(linear.clone());
    destination.green_trc = Some(linear.clone());
    destination.blue_trc = Some(linear);
    let input_layout = match source.color_space {
        DataColorSpace::Rgb => Layout::Rgba,
        DataColorSpace::Gray => Layout::Gray,
        _ => anyhow::bail!("Unsupported ICC color space: {:?}", source.color_space),
    };
    let transform = source.create_transform_f32(
        input_layout,
        &destination,
        Layout::Rgba,
        TransformOptions {
            allow_extended_range_rgb_xyz: true,
            ..Default::default()
        },
    )?;
    // Transform bounded chunks in parallel, each worker reusing its own scratch
    // buffers, rather than allocating a second full f32 image. Every chunk is
    // independent, so the result does not depend on the thread count.
    const CHUNK: usize = 4096;
    let count = rgba.len() / 4;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(count)
        .context("Could not allocate the working image")?;
    pixels.resize(count, [f16::ZERO; 4]);
    pixels
        .par_chunks_mut(CHUNK)
        .zip(rgba.par_chunks(CHUNK * 4))
        .try_for_each_init(
            || (Vec::new(), Vec::new()),
            |(output, gray): &mut (Vec<f32>, Vec<f32>), (pixels, chunk)| -> Result<()> {
                output.clear();
                output.resize(chunk.len(), 0.0);
                if input_layout == Layout::Gray {
                    // Decoded gray samples are replicated into RGB; CMS must still see one channel.
                    gray.clear();
                    gray.extend(chunk.as_chunks::<4>().0.iter().map(|p| p[0]));
                    transform.transform(gray, output)?;
                } else {
                    transform.transform(chunk, output)?;
                }
                for ((pixel, rgb), original) in pixels
                    .iter_mut()
                    .zip(output.as_chunks::<4>().0)
                    .zip(chunk.as_chunks::<4>().0)
                {
                    *pixel = [
                        f16::from_f32(rgb[0]),
                        f16::from_f32(rgb[1]),
                        f16::from_f32(rgb[2]),
                        f16::from_f32(original[3]),
                    ];
                }
                Ok(())
            },
        )?;
    Ok(pixels)
}

#[cfg(test)]
#[path = "../tests/unit/lib_tests.rs"]
mod tests;
