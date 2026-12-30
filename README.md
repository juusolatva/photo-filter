# Photo Filter Studio

[![CI](https://github.com/juusolatva/photo-filter/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juusolatva/photo-filter/actions/workflows/ci.yml)
[![Security](https://github.com/juusolatva/photo-filter/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/juusolatva/photo-filter/actions/workflows/security.yml)
[![Quality Gate Status](https://sonarcloud.io/api/project_badges/measure?project=juusolatva_photo-filter&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=juusolatva_photo-filter)
[![CodeScene Average Code Health](https://codescene.io/projects/88709/status-badges/average-code-health)](https://codescene.io/projects/88709)
[![Coverage](https://sonarcloud.io/api/project_badges/measure?project=juusolatva_photo-filter&metric=coverage)](https://sonarcloud.io/summary/new_code?id=juusolatva_photo-filter)
[![Rust](https://img.shields.io/badge/rust-2024%20edition-orange?logo=rust)](Cargo.toml)

A native Rust photo editor for Linux and Windows. It has a GPU viewport with full-resolution refinement, an edit and preset model, and a pointwise renderer (basic adjustments, tone curves, HSL mixer, color grading, channel mixer and monochrome, `.cube` LUTs and vignette) shared by preview and tiled PNG/JPEG/WebP/TIFF export. Spatial filters, grain and the custom filter stack are not implemented yet; see [the implementation plan](PLAN.md) for status.

For hands-on checks, use the [Linux and Windows test checklist](docs/manual-testing.md).

Implemented: background JPEG/PNG/WebP/TIFF loading, EXIF orientation, embedded ICC conversion to straight linear Rec.2020 in half-float storage, alpha-aware 2048px proxies, and a GPU basic-adjustment viewport with fit, pan and pointer-centered zoom. Opening another image discards stale decode results. Images exceeding the initial per-image 2 GiB estimated working budget are rejected with an error. Input files are capped at 512 MiB (data appended while decoding is ignored), and ICC/EXIF metadata at 16 MiB each, checked before it is loaded or decompressed; decoder limits also apply. These are allocation guards, not a hard process memory limit. Tagged grayscale profiles are converted using their original single-channel layout.

## Installing

Packages for Linux and Windows (x86_64) are on the [Releases](https://github.com/juusolatva/photo-filter/releases) page, each with a `.sha256` file (check it with `sha256sum -c FILE.sha256`). Unpack one and run `filter-app` (`filter-app.exe` on Windows). The Linux package needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later), a Vulkan driver and the X11 or Wayland runtime libraries. On glibc older than 2.39 the loader prints a harmless notice about a weak version. To check that a download was built by this repository's release workflow, run `gh attestation verify FILE --repo juusolatva/photo-filter`. `filter-app --version` prints the version. Maintainers: see [Releasing](docs/releasing.md).

## Running from source

```sh
cargo run -p filter-app -- path/to/photo.jpg
cargo run -p filter-app -- --software-gpu path/to/photo.png
```

Use **Open image**, **Ctrl+O**, or drag a file onto the window. Drag to pan, scroll to zoom, and select **Fit** to reset the view. **100%** shows one source pixel per physical display pixel, with pixel-aligned panning; this scale survives window resizing and display scaling changes until you scroll or select Fit. Exposure ranges from −5 to +5 EV. Relative temperature/tint, brightness, contrast, highlights/shadows, whites/blacks, vibrance and saturation range from −1 to +1. All edits leave the source untouched; **Reset adjustments** returns these controls to neutral while preserving other edit sections; like every section's Reset, it is disabled while already neutral. Side-panel sections follow the processing order (Basic, Channel mixer, Tone curve, Color mixer, Color grading, Look, Vignette), then Presets and Export; every section collapses, with Basic, Tone curve and Export open initially.

At 100% zoom and above, visible regions progressively refine with
full-resolution source tiles. A background worker uploads one tile at a time on the
viewer's GPU device, while the proxy fills areas awaiting refinement. The cache holds
at most 63 source tiles of up to 512 × 512 pixels, with one-pixel filtering borders,
within a 128 MiB texture-payload budget (excluding driver overhead and in-flight work).
Very large visible source regions refine a central subset and retain the proxy elsewhere.
Tiles survive panning and adjustment changes; each draw uses the current basic settings,
and results from a previous image are discarded. No full-image GPU texture or region
readback is required. Spatial filtering remains pending.
Below 100%, the area-filtered proxy stays visible to avoid aliasing from minifying
single-level source tiles; filtered region rendering at intermediate scales remains pending.
Viewport bilinear interpolation uses explicit float math to avoid adapter-dependent
sampler weight precision near high-contrast tile boundaries.
All tiles derive sampling coordinates from the same physical viewport bounds,
including its window offset, rather than interpolating UVs over individual quads.
Tile uniform buffers and bind groups are reused across repaints, with parameter updates
batched through reusable staging memory. A failed tile leaves its area on the proxy while
other tiles continue refining. **Retry preview** frees the cache and retries failed tiles
without reopening the image. An unavailable worker is reported separately.

The adjustment panel shows a live 256-bin **RGB/luminance histogram** of the whole
edited preview, independent of pan or zoom. Hover it for channel clipping counts,
sample counts and transparency details. Fully transparent pixels are excluded;
partial alpha counts once, before checkerboard compositing or export flattening.
RGB clipping counts preview pixels with any sRGB channel at black or white, including
exact endpoints. Counts describe the proxy rather than full-resolution export pixels.
Older curves are dimmed and marked **Updating…** while the current edit is measured;
results from superseded edits/images cannot replace current data. Failed readback
offers **Retry histogram**. See [the histogram contract](docs/histogram.md).

Hover over the image for a **Cursor color** readout below the histogram: source
pixel coordinates, edited RGB/hex, Oklab and alpha. It measures the original
full-resolution pixel at every zoom level, so Fit/bilinear screen colors can differ.
RGB/hex use nearest 8-bit clipped sRGB; Oklab describes the same output color,
with alpha separate and no checkerboard, flattening or dithering. Transparent
pixels show no hidden color. Leaving the image clears the reading; older
cursor/edit/image results are discarded. **Retry color probe** recovers a failed
readback. Sampling is bounded and asynchronous on the viewer's device.
See [the cursor probe contract and manual checks](docs/probe.md).

Under **Tone curve**, choose **RGB**, **Red**, **Green** or **Blue**. Click the plot
to add a point, drag a point to move it, and double-click or right-click a point to
remove it. Endpoints move only vertically, and points keep their order. The readout
shows the hovered or dragged point as input → output on a 0–255 scale. **Reset curve**
restores the selected channel. Curves apply after the basic tone controls and before
the HSL mixer, vibrance/saturation and grading, as smooth curves that do not overshoot their points. Each drag
or click is one undo step. Preview, histogram, cursor color and export all include
the curves. See [tone curves](docs/pointwise.md#tone-curves) for the exact domain.

Expand **Color mixer (HSL)** to shift, saturate or lighten eight color bands (red,
orange, yellow, green, aqua, blue, purple, magenta). Choose the **Hue**,
**Saturation** or **Luminance** tab, or **All**. Sliders show −100 to +100; the hue
slider at full scale rotates a band by up to 30° of OkLCh hue, saturation −100 removes a
band's chroma and +100 doubles it, and luminance ±100 scales its lightness by about ±1.5
stops. Double-click a slider to zero it; **Reset hue/saturation/luminance** zeroes one
channel of all bands and **Reset HSL** zeroes everything. Each drag or reset is one undo
step. The mixer runs after the curves and before vibrance/saturation. It leaves
near-neutral colors alone (chroma below about 0.005 is untouched and fades in by
0.04), and neighboring bands blend smoothly. Adjacent bands with strongly opposed hue
shifts compress the hues between them. See
[the HSL mixer](docs/pointwise.md#hsl-mixer) for the algorithm.

Expand **Channel mixer** to remix the red, green and blue channels or convert to black
and white. Unchecked, **Monochrome** shows a 3x3 grid of output-channel rows in linear
sRGB, as percent of each input channel, with a sum per row (flagged when not about 100%,
which would shift neutral grays), **Normalize rows** and **Reset channel mixer**. Checking
**Monochrome** outputs the luminance of the mixed color: three gray-weight sliders
replace the grid, with preset buttons for Luminance, Panchromatic, Orthochromatic and
yellow, orange, red and green filters. Unchecking Monochrome while all three rows are equal
(a preset or slider edit) also resets the matrix to the identity, as one undo step. The mixer
runs right after exposure and white balance, before tone. HSL does not affect a pure mono
image; grading still tints it. See
[the channel mixer](docs/pointwise.md#channel-mixer-and-monochrome).

Expand **Color grading** for shadows, midtones and highlights tints. Choose a wheel tab,
then set **Hue** (0–360° of OkLCh hue), **Chroma** and **Lightness**; **Balance** moves the
pivot between shadows and highlights (positive grows highlights). Hue and Balance alone do
nothing: a wheel acts once its chroma or lightness is nonzero. Grading runs last, so it
still tints when Saturation is −100, and it tints neutral grays. **Reset shadows/midtones/
highlights** and **Reset grading** are one undo step each. See
[color grading](docs/pointwise.md#color-grading) for the masks and constants.

**Before/after** in the toolbar splits the canvas: the unedited source is left of a
draggable divider and the edit is to its right. The divider stays at its place on the
canvas while you pan and zoom, and refined full-resolution tiles split exactly like the
proxy. Hold **Space** to show the original across the whole canvas. Holding Space also
stops it from clicking a keyboard-focused button, but has no effect while a text field
has focus. The histogram, cursor color and export always describe the edited image.

**Shadow clipping** and **Highlight clipping** checkboxes below the histogram (or
**J** to toggle both) flag clipped pixels in the viewport: blue where any channel of
the output displays as 8-bit black, red where any displays as 8-bit white (the
histogram's clipping tests with a half-step margin). It is a display aid only: export, histogram and cursor color are unchanged, and
it also flags the original shown by Before/after or Space. See
[the clipping overlay](docs/histogram.md#clipping-overlay).

**White balance picker** (button above the Temperature slider, or **W**) sets
Temperature and Tint together from the image. Click a neutral gray or white area: the
average of the 5 x 5 original pixels around the click (alpha-weighted, clipped at the
image edges) becomes neutral at the white balance stage, as one undo step, and the
picker turns off. Dragging still pans; **Esc**, the button or **W** again cancels (holding W toggles once);
clicks on the letterbox or the Before/after divider do nothing. The status line below
the button shows the source pixel and the result, or why nothing changed (transparent,
too dark, invalid color). The result ignores the current Temperature, Tint and exposure.
Later per-channel stages such as RGB curves can reintroduce a cast, and a strongly
colored pick is limited to the slider range. See
[white balance](docs/pointwise.md#white-balance-picker).

**Undo** and **Redo** in the toolbar (**Ctrl+Z**, and **Ctrl+Shift+Z** or **Ctrl+Y**)
step through whole-edit history. A slider drag, a held key or a typed slider value
(applied on Enter or focus loss) is one step; preset application and **Reset adjustments**
are also steps. Changes settle once no pointer button or key is held. While a text field
has focus, the shortcuts are left to the field. Undo during an unfinished drag first
records it, so redo can return to it. Opening an image clears history. History keeps at most
100 steps and about 64 MiB of estimated edit data (relevant only for presets with large
unknown future filters), dropping the oldest first. Exports keep the settings they captured.

Expand **Look (LUT)** and use **Load .cube…** to import a 3D `.cube` LUT (sizes 2 to 65, assumed sRGB-encoded input and output). A strength slider (0 to 100%) and **Remove** follow; each is one undo step, and the look appears in the preview, histogram, cursor color and export. Interpolation is tetrahedral on an f16 lattice, rendered by the same WGSL and CPU reference as the other adjustments. `.cube` import only; no `.cube` export yet. See [the LUT stage](docs/pointwise.md#cube-lut-look).

Expand **Vignette** for Amount (negative darkens toward the corners, positive lightens), Midpoint, Roundness (0 follows the image shape, +100 is a circle, −100 a rounded rectangle) and Feather. It is relative to the crop rectangle (always the full image in v1), runs after the LUT, and appears in the preview, histogram, cursor color and export, seamless across full-resolution tiles. Double-click a slider to reset it; **Reset vignette** resets all four. Each gesture is one undo step. See [the vignette stage](docs/pointwise.md#vignette).

Under **Presets**, use **Load preset…** (or drop a `.pfpreset.json` file), choose sections, and **Apply selected sections**. Unsupported active effects leave the current edit intact with an explanation; unknown future filters are preserved and skipped. **Save preset…** captures the current adjustments and selected sections as versioned JSON (a preset with a LUT embeds it and is schema 2, which older builds reject) with a native overwrite dialog and atomic publication. Imports and serialized saves are limited to 16 MiB. See [the preset workflow and merge contract](docs/presets.md).

Choose **PNG**, **JPEG**, **WebP**, or **TIFF** under **Format**, choose **Full**, **Long edge**, or **Percentage** under **Size**, then **Export…**.
Full resolution is the default. Long-edge pixels and integer percentages (1–100%)
reduce only, preserve aspect ratio to the nearest pixel, and show the output dimensions.
The save dialog captures the source, adjustments and export settings. PNG offers 8-bit or
16-bit sRGB with straight alpha (`.png`, default 16-bit). Eight-bit PNG includes optional
seeded RGB dithering; alpha uses nearest rounding without noise. JPEG produces 8-bit
sRGB (`.jpg`/`.jpeg`), with quality 1–100 (default 90), a selectable background (default white) for linear-light alpha
flattening, and optional seeded dithering that preserves solid 8-bit levels and clipped
black/white. WebP produces lossless 8-bit sRGB RGBA (`.webp`) with straight alpha and
optional seeded RGB dithering. Losslessness applies after color conversion and quantization;
decoded pixels match 8-bit PNG with the same settings, including hidden RGB at zero alpha.
TIFF produces uncompressed 8/16-bit sRGB RGBA (`.tif`/`.tiff`, default 16-bit),
with explicitly marked straight alpha and optional seeded RGB dithering at 8-bit.
Sixteen-bit PNG/TIFF never dither. All formats embed an output sRGB ICC profile.
PNG/JPEG/WebP validate nonempty source EXIF,
preserving it with recognized orientation reset to `1`.
Malformed or oversized EXIF fails without replacing the destination; empty EXIF is omitted.
JPEG EXIF is limited to 65527 bytes. TIFF omits source EXIF and writes Orientation=1;
the format controls state that camera metadata is omitted. See [the export contract](docs/export.md) for metadata
limitations. Colors outside sRGB are clipped. Editing or opening another image can continue
during export; **Cancel export** stops the captured job. Failure or cancellation before
publication leaves an existing destination untouched. Cancellation is checked within
CPU conversion bands as well as rendering and encoding. WebP cancellation during internal
frame compression waits for that pass to finish before discarding the result.
New exports use normal creation
permissions; replacements preserve existing Unix permission bits.

Resizing averages rendered pixels in linear light with alpha weighting, after the
basic adjustments and before color conversion/quantization. Transparent hidden color
does not darken edges; footprints containing only transparent samples produce zero RGB. Full-size
exports preserve hidden RGB as before. Reduction streams row bands with at most 64 MiB
of additional resize rows; there is no full resized working-image allocation. Every
source tile is still rendered. Enlargement and output sharpening remain pending.

Export shares the viewer's GPU device and submits one tile at a time, with asynchronous readback and non-blocking polling on a dedicated worker. It never allocates a full-image GPU texture or readback buffer. Tiles fit granted texture/buffer/dispatch limits, and padded 256-byte staging rows are stripped on readback. PNG encoding streams row bands, targeting 32 MiB per band (or one scanline for exceptionally wide images), plus tile buffers and the immutable half-float source. JPEG uses an additional RGB8 CPU buffer (3 bytes/pixel, capped at 512 MiB) for its explicit encoder. WebP uses an additional RGBA8 CPU buffer (4 bytes/pixel, capped at 512 MiB), plus encoder-owned transformed pixels and compressed frame data; the cap does not bound total process memory. WebP dimensions must each be 1–16384 pixels. Use a release build for large photos.

TIFF streams the same GPU row bands into strips targeting 1 MiB (or one wider scanline),
with a fallibly allocated conversion buffer and no full-image CPU output buffer.
Its uncompressed pixel payload is capped at 512 MiB, excluding headers/profile/strip tables;
the current import pixel budget keeps app exports below that bound. TIFF metadata is read
before applying pixel decoding limits so small tagged images retain their ICC profiles.

Rust 1.95 or newer is required by the locked GUI dependencies; the workspace uses edition 2024. The lockfile pins compatible eframe/egui-wgpu 0.38 and wgpu 30. Linux needs a Vulkan driver and the X11 or Wayland runtime libraries. Native file dialogs use `xdg-desktop-portal` and an installed portal backend; command-line paths and drop remain available without it. `--software-gpu` requires Mesa lavapipe on Linux or a WARP adapter on Windows. `WGPU_BACKEND` can restrict selection to `vulkan`, `dx12` or `metal`; GL is rejected.

```sh
cargo fmt --all --check
cargo check --workspace --locked
cargo test --workspace --locked
# Explicit integration test; fails if a software adapter is unavailable:
cargo test -p filter-gpu --tests --locked -- --ignored
# Basic-control and resizing tests for all export formats; needs a software adapter:
cargo test -p filter-app --locked image_exports_render -- --ignored
# Headless app shell: whole-window egui frames with queued input; needs a software adapter:
cargo test -p filter-app --locked app::tests -- --ignored
# >36MP export regression; requires roughly 800 MiB RAM. Test builds use
# opt-level 1 (dependencies 2) with debug assertions on, so it takes a minute or two:
cargo test -p filter-app --locked large_image_exports -- --ignored --nocapture
```

[The CI workflow](.github/workflows/ci.yml) runs on pull requests, merge-queue
checks, pushes to `main`, a weekly schedule (Mondays, 04:43 UTC) and manual dispatch. Its Ubuntu 24.04 and Windows 2025 jobs install stable Rust,
check formatting and Clippy, and run the locked workspace tests. Both jobs explicitly
run all ignored software-GPU tests serially, including the 36.6MP export regression;
a missing adapter fails the job. Ubuntu installs Mesa lavapipe and selects its Vulkan
ICD through the shared [setup-lavapipe](.github/actions/setup-lavapipe/action.yml)
action; Windows selects DX12 and requests the built-in WARP fallback. Test logs print
adapter details. Tests honor `WGPU_BACKEND` and continue to reject GL. Dependency
caches are saved only from `main`, and newer runs cancel superseded runs on the same ref.
The app-shell tests run whole-window egui frames against a software device with
synthetic pointer, scroll, drop and dialog-result input. These headless checks do
not exercise native window interaction, rendering to a surface or file dialogs.
Software-GPU viewport tests run before the separate large-image regression so
rendering failures surface without waiting for the 36.6MP exports.

The separate **SonarQube** job runs the workspace tests, including the ignored
software-GPU regressions on lavapipe, with `cargo-llvm-cov` and uploads LCOV
coverage and source analysis to SonarQube Cloud.
Fork and Dependabot pull requests still run coverage but skip the authenticated
analysis, and merge-queue runs only gate the merge. Pushes to `main`,
same-repository pull requests, weekly scheduled runs and manual runs publish analysis using the repository's `SONAR_TOKEN` secret. Scanner packages use a weekly
cache saved only from `main`. The coverage report excludes only the slow
large-image export regression, which continues to run in the Linux/Windows matrix.
Unit-test modules live under each crate's `tests/unit` directory so coverage
excludes their bodies and SonarCloud can detect them as tests; long ones are
split into child modules in a directory of the same name. GPU tests get their
devices from `filter_gpu::testing` (the `test-support` feature, enabled only
for tests), which requests the same limits as the app; tests of limit handling
ask for explicit lower limits. CI passes an
absolute LCOV path because SonarCloud analyzes each crate as a separate module.
The scan step pins the SonarCloud URL in its arguments, overriding checked-out
configuration.

GPU tests check both sRGB viewport paths and alpha compositing, CPU/GPU parity across all basic controls, tiled-vs-untiled output, straight alpha, HDR/negative working values, and unaligned edge tiles. An additional app test checks PNG, JPEG, WebP and TIFF output against a captured basic-adjustment snapshot. The large export test processes a 6101 × 6001 image (36,612,101 pixels) with a granted 2048px texture limit and 256 MiB buffer limit, then checks every decoded 8/16-bit PNG/TIFF, lossless WebP and JPEG pixel (with a lossy tolerance for JPEG), plus a 257 × 253 streamed reduction. Both source dimensions exceed the texture limit, and a full-image readback would exceed the buffer limit. Ordinary workspace tests cover tile planning, output depth/profile/alpha, EXIF preservation and export/reload across all eight orientations for PNG/JPEG/WebP sources in both byte orders, PNG/TIFF bit depth, PNG/WebP/TIFF straight alpha and seeded dithering, JPEG quality and linear-light flattening, area-resize dimensions/color/alpha/band invariance, stream errors, and failure-safe file publication/cancellation. The app/export path polls without blocking. GPU parity and viewport test harnesses use bounded blocking polls for deterministic readback.

The region-preview software-GPU test compares cached tiles against untiled rendering
at native and fractional scales, including alpha, clipped regions and filtering seams
on both sRGB viewport paths. It also covers stale image uploads, adjustment changes,
cache reuse and eviction, persistent bindings across edits/panning, and injected tile
failures, retry, channel backpressure and worker disconnection. Ordinary tests cover the
100% refinement threshold, fractional tile coverage, memory bounds
and physical-pixel alignment at several display scales. Native Linux/Windows interaction
and refinement latency still require desktop validation.

Histogram GPU tests compare the CPU reference against neutral, exposure, mixed
adjustments, HDR/negative values, partial/zero alpha and invalid samples. They check
independent double-buffered jobs, saturation of both slots, recycled counter clearing,
source replacement and device/source limits. The app's headless UI test checks edit
coalescing, idle behavior and reserved-panel rendering; ordinary tests reject stale
image/edit results and cover retry, bins, luminance and clipping semantics.

Phase 1 adds concrete `EditState`, versioned preset JSON, selective section patches, transactional merges, unknown-node preservation, and desktop preset file save/load. The app uses `EditState` for all basic controls. A shared WGSL renderer drives preview and export, with a rayon CPU reference. Tone curves, the HSL mixer, color grading, the channel mixer, monochrome, `.cube` LUT import and the vignette render too; detail, defringe and custom nodes remain pending. See [the pointwise algorithms and API](docs/pointwise.md) and [the model and preset contract](docs/presets.md).

The workspace separates reusable image/color primitives (`filter-core`), device-sharing GPU rendering (`filter-gpu`), decoding and metadata (`filter-io`), and the desktop UI (`filter-app`). Neither the core, GPU, nor I/O crates depend on egui.

Remaining Phase 0 work: large rotated/wide-gamut image performance checks and Linux/Windows desktop validation. Perceptual gamut mapping, display dithering, other export formats/settings, a preset browser/thumbnails and additional filters are still pending. See [PLAN.md](PLAN.md) for the full roadmap.

## License

[MIT](LICENSE)
