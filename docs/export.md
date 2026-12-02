# Image export and metadata

Desktop export renders the captured source and basic adjustments at full resolution by default.
Choose Full, Long edge in pixels, or Percentage (integer 1–100%) under Size; the
controls show the resulting dimensions. Both resize settings reduce only: a long
edge larger than the source retains its size. Dimensions are rounded to the nearest
pixel (halves upward), with at least one pixel per axis, using the already oriented source.
Size is captured when the save dialog opens, together with format and adjustments.
Choose PNG for 8-bit or 16-bit sRGB RGBA with straight alpha (default 16-bit),
JPEG for 8-bit sRGB RGB with quality 1–100 (default 90), lossless WebP for
8-bit sRGB RGBA with straight alpha, or uncompressed TIFF for 8/16-bit sRGB RGBA
with straight alpha (default 16-bit). All embed an output sRGB ICC profile.
PNG/JPEG/WebP retain validated source EXIF; TIFF omits it and explicitly writes Orientation=1.
The chosen format must match the filename: `.png`, `.jpg`/`.jpeg`, `.webp`, or `.tif`/`.tiff`,
case insensitive. The native save dialog confirms existing destinations.

The pipeline is headless and split by crate, so a command-line front end can reuse it:
`filter_gpu::TiledRenderer::render_bands` renders full-width row bands one tile at a time,
and `filter_io::write_export` reduces (`filter_io::ExportResize`/`ResizeBands`), encodes and
publishes them atomically. The desktop app's `ExportJob` only runs the two on a worker thread
and reports progress. Cancellation is the typed `filter_core::Cancelled` error, recognized
through any wrapping by `filter_io::is_cancelled`, so a genuine failure that races a cancel
request is still reported as a failure.

JPEG composites straight alpha against a user-selectable sRGB background (default white).
The background is converted to linear sRGB and composited with the rendered linear RGB
before output transfer and quantization; a half-transparent black pixel over white is
about 188/255. Zero-alpha pixels ignore hidden RGB. Colors outside the final
sRGB gamut are clipped. Eight-bit PNG/WebP/TIFF RGB and JPEG use seeded triangular dithering
(±1 quantization step) by default; each format has a checkbox to disable it. PNG and WebP alpha use nearest rounding
without dithering, preserving transparency independently of the noise seed. TIFF alpha uses the same rounding. PNG, WebP and TIFF store
straight color, including hidden RGB at zero alpha, without compositing. Exact 8-bit
levels (within 0.0001 of a code step for floating-point transform error), including solid backgrounds and clipped black/white,
are preserved without noise. Noise depends on pixel/channel index and seed,
so changing tile, band or TIFF strip boundaries does not change it. Sixteen-bit PNG/TIFF always quantize
without dithering. Gamut compression and other output color spaces remain pending.

The active `.cube` LUT and its strength are part of the immutable export snapshot taken when
the save dialog opens, so replacing or removing the LUT, or changing its strength, during an
export does not affect it. The LUT applies in every format and size, before resizing and output
conversion. Tiled export uploads one exactly sized LUT texture per export (not per tile), and
it is exported as rendered, not as a `.cube` file: `.cube` export is not implemented.
The f16 lattice carries its quantization into 16-bit output (see [the LUT stage](pointwise.md#cube-lut-look)).

The vignette is captured in the same snapshot. Tiles evaluate it at integer global source
pixel coordinates, so it is seamless across tiles and identical to an untiled render, and a
resized export area-reduces the vignetted full-resolution pixels (see
[the vignette stage](pointwise.md#vignette)).

Resizing area-filters the rendered full-resolution row bands on the CPU, after all
implemented pointwise adjustments and before output color conversion, alpha flattening,
dithering and quantization. It averages premultiplied linear Rec.2020 RGB and alpha,
then returns to straight alpha in half-float storage. Negative and HDR finite RGB
are retained until output conversion. Fully transparent hidden color contributes nothing;
a footprint containing only transparent samples produces zero RGB. Non-finite RGB channels contribute zero;
non-finite alpha becomes zero, and finite alpha is clamped to [0,1] for filtering.
Full or equivalent dimensions bypass filtering exactly, preserving hidden color.
This is area reduction; enlargement and output sharpening remain pending.

Integer footprint boundaries use global source/output coordinates. One horizontally
filtered row is cached for vertical overlaps, so changing GPU tile or input band
sizes does not change output pixels. Resizing retains one input band and two f64
output-width rows plus one f16 output row. The three resize rows are capped at a
combined 64 MiB with fallible allocation, in addition to the normal source, GPU tiles,
input band and format-specific encoder buffers. It never allocates a full resized
working image. Every source tile is still rendered; reducing output dimensions reduces
encoder memory, not source rendering work. Cancellation is checked at most every
4096 horizontal sample contributions, during vertical accumulation/output conversion,
and when requesting bands. Source bands must be nonempty full-width rows; an empty
band before, between, or after the source rows fails immediately. Invalid source
streams and late producer failures abort
publication in all formats. Pixel-scale filters are not implemented yet; their future
execution must respect output-pixel dimensions as specified in the plan.

All formats stream GPU tiles into bounded row bands and publish the completed file
atomically. Editing, changing export controls or opening another image does not change
the source, settings or metadata of an active export. Progress reserves a final step for
encoding and publication. Cancellation is checked between tiles, during GPU readback,
once per 4096 pixels during CPU conversion, and on buffered file writes during
encoding. CPU conversion runs in parallel over groups of 32 such chunks (128Ki pixels; all
checks for a group come first, so a cancellation waits for at most one group), and per-pixel dithering is seeded by pixel index, so output is
byte-identical regardless of thread count. WebP's encoder compresses the full frame into an internal buffer
before its first output write; cancellation during that pass waits for compression
to finish, then prevents publication. Failed/cancelled work leaves the destination intact and removes the
temporary file. New files use normal creation permissions; replacements preserve existing
Unix permission bits. Exporting to a symbolic link replaces its target and keeps the link,
as preset saves do; a broken link is an error rather than being replaced.

PNG encoding streams; its converted-pixel buffer holds at most one 128Ki-pixel group (up to 1 MiB), never a full large image. The explicit `image`
JPEG encoder uses an RGB8 CPU buffer (3 bytes per pixel) in addition to the current
row band, tile buffers and immutable half-float source. This output buffer is capped
at 512 MiB with fallible allocation. WebP needs an RGBA8 CPU buffer (4 bytes per pixel),
also capped at 512 MiB with fallible allocation, plus encoder-owned transformed pixels
and a compressed frame buffer. The cap covers the input RGBA buffer, not total encoder
or process memory. TIFF streams into a fallibly allocated strip buffer targeting 1 MiB
(or one wider scanline), plus small encoder-owned strip tables. It does not allocate a
full-image CPU output buffer. TIFF's uncompressed pixel payload is capped at 512 MiB
(4 bytes/pixel at 8-bit, 8 at 16-bit); this excludes headers, ICC and strip tables and keeps
classic TIFF offsets below 4 GiB. The app's import pixel budget stays below this cap.
No format allocates a full-image GPU output texture or readback buffer.
JPEG dimensions must each be between 1 and 65535; lossless WebP dimensions must each
be between 1 and 16384. Invalid dimensions and buffer limits fail before requesting bands.

Available source EXIF bytes are copied into the PNG eXIf chunk, JPEG APP1 segment,
or WebP EXIF chunk. A recognized IFD0
Orientation tag is reset to `1` using `image::metadata::Orientation::remove_from_exif_chunk`:
the decoder has already applied the rotation or reflection to the pixels. Source metadata
is never modified. Both little-endian and big-endian EXIF are supported. Camera tags,
timestamps, unknown tags and their offsets remain intact because no metadata is repacked.

This is orientation normalization, not a general metadata rewrite. Other source
descriptions, including dimension tags, EXIF color-space tags and embedded thumbnails,
remain unchanged and may describe the original image. The encoded dimensions and output ICC
profile describe the exported pixels. Missing, invalid or unrecognized orientation is
left unchanged, matching the decoder's interpretation. No EXIF is synthesized when none
is available; the current TIFF decoder does not expose source EXIF. XMP and other metadata
outside the retained EXIF payload are not copied.

The `filter-io` API `write_srgb_png` accepts `PngOptions` (channel depth and optional
dither seed), optional raw EXIF from `image::ImageDecoder`, and already oriented pixels. EXIF is limited to 16 MiB,
matching the import limit; oversized metadata fails before writing the PNG header.
Empty EXIF is omitted. Nonempty EXIF is checked with the strict `kamadak-exif`
reader before any PNG bytes are written. Malformed headers, directories or value
offsets fail export with an `Invalid source EXIF metadata` error, leaving an existing
destination untouched. Structurally valid metadata with missing or unrecognized
orientation is retained.
`write_srgb_png_cancellable` also accepts a cancellation predicate. PNG and TIFF share
one `BitDepth` setting (default 16-bit, which never dithers).

Workspace tests export and reload PNG/JPEG/WebP sources with each of the eight EXIF
orientations and both byte orders. They check pixel positions and values, dimensions,
orientation normalization, output ICC, camera metadata preservation and source immutability.
The software-GPU basic-adjustment export regression also verifies EXIF in the tiled path.

The `write_srgb8_jpeg` API accepts the same band layout and optional source EXIF with
`JpegOptions` for quality, background and optional dither seed.
`write_srgb8_jpeg_cancellable` additionally accepts a cancellation predicate for CPU
conversion; the app supplies its captured job flag and checks encoding writes as well.
The APP1 segment's 65535-byte length includes two length bytes and the six-byte `Exif\0\0` prefix, allowing **65527 raw
EXIF bytes**. Larger metadata fails before consuming any bands or writing output; it is
never silently truncated or stripped. PNG and WebP retain the 16 MiB EXIF limit. Empty EXIF is
omitted in all formats, and the shared strict validation/orientation normalization has
the same preservation limitations described above. ICC describes the output pixels;
other source EXIF color-space/dimension/thumbnail descriptions remain unchanged.

JPEG tests cover linear-light alpha flattening over a colored background, hidden color,
quality-dependent compression, seeded/band-independent dithering, ICC and EXIF roundtrips
in both byte orders and all eight orientation values, invalid input and APP1 limits,
producer failures, cancellation within a single conversion band and during encoding,
solid/clipped levels with dithering enabled, and non-finite RGB without panics.
PNG tests cover both depths, straight alpha and hidden color, seeded/band-independent
dithering with unchanged alpha, undithered 16-bit output, clipping/non-finite values,
metadata roundtrips and cancellation during conversion and encoding. Software-GPU tests
compare both PNG depths, WebP and JPEG against captured CPU adjustments, check that different
tile sizes produce identical PNG8/WebP pixels, and check every output pixel of a >36MP image
with a 2048px device texture limit (within JPEG's lossy tolerance).

The `write_srgb_tiff` and `write_srgb_tiff_cancellable` APIs accept `TiffOptions`
(depth, optional dither seed; default 16-bit with `Some(0)` ignored at that depth)
and the same row-major band layout. They require `Write + Seek` positioned at offset zero.
The explicit `tiff::encoder::TiffEncoder` writes RGB plus an `UnassociatedAlpha`
extra sample (`ExtraSamples=2`), the output sRGB ICC, and `Orientation=1`.
Using the underlying encoder allows bounded strip streaming and an explicit alpha tag.
Sixteen-bit samples are written in native byte order with the matching TIFF header.
Both depths share PNG's quantization, including hidden RGB at zero alpha.

TIFF deliberately accepts no EXIF argument: camera tags, timestamps, thumbnails and
other source EXIF are omitted, including malformed captured EXIF. The format controls
state this before export. XMP is also omitted. Cancellation checks conversion every
4096 pixels, strip writes and finalization; the app checks writes, seeks and publication.
Under/overlength bands, producer failures, write/seek/finalization/flush errors and
cancellation propagate without publishing the temporary file. TIFF metadata is read
before applying `image`'s pixel decoding limits on import, avoiding silent ICC loss
for small images whose profile is larger than the pixel buffer.

TIFF tests check exact PNG parity at both depths across seeds/bands/strips, partial
final strips, scanlines wider than the strip target, hidden color/alpha, clipping and
non-finite values, tags/ICC, input limits and all I/O failure paths. Oriented PNG/JPEG/WebP
sources export/reload through TIFF across all eight orientations and both EXIF byte orders.
Software-GPU tests compare both TIFF depths against PNG at different tile sizes and
validate every pixel of the 36.6MP fixture with bounded strip/row decoding.

The `write_srgb8_webp` and `write_srgb8_webp_cancellable` APIs accept the same band layout
and optional raw source EXIF, with `WebPOptions` for an optional dither seed (default `Some(0)`).
They use `image::codecs::webp::WebPEncoder::new_lossless` with RGBA8. Losslessness applies
to the converted, clipped and quantized bytes: working half-float values still undergo
8-bit quantization, and enabled dithering changes those values before compression.
With the same rendered pixels and seed, decoded WebP matches decoded 8-bit PNG exactly,
including hidden RGB at zero alpha. EXIF is validated before allocation/consuming bands;
invalid lengths, producer errors and cancellation during conversion fail before encoding.
WebP tests exercise exact RGBA equality against PNG8 for several seeds/band sizes, the
16384px dimension boundary, buffer/metadata limits, invalid streams, output/flush failures,
and cancellation during conversion and output writes with destination preservation.

Resize tests compare an independent direct 2D area reference across fractional ratios,
thin images, negative/HDR/alpha pixels and band sizes, plus limits, non-finite values,
stream failures and cancellation. Software-GPU tests cover every format/depth,
nonlinear captured adjustments, long-edge/percentage/identity sizes, metadata,
dither/tile invariance, and 6101 × 6001 to 257 × 253 reduction with all tiles consumed.
Source EXIF dimension and thumbnail tags are retained unchanged when resizing, subject
to the metadata limitations above; encoded dimensions describe the resized image.
