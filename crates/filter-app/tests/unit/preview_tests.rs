use super::{
    Arc, BasicAdjustments, CACHE_BYTES, CACHE_TILES, DecodedImage, FrameUpdates, RegionPreview,
    Request, TILE_EDGE, Tile, ViewportFrame, ViewportRenderer, egui, mpsc, needs_regions,
    pixel_aligned, visible_tiles, with_border,
};
use filter_core::ImageBuffer;
use filter_gpu::{FrameDraw, SourceTexture};
use half::f16;
use std::time::{Duration, Instant};

fn rect(x: f32, y: f32, width: f32, height: f32) -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, height))
}

#[test]
fn minified_views_keep_the_area_filtered_proxy() {
    for proxy_scale in [0.01, 2048.0 / 6000.0, 0.75] {
        for physical_scale in [proxy_scale, (proxy_scale + 1.0) * 0.5, 0.999] {
            assert!(!needs_regions(proxy_scale, physical_scale));
        }
        assert!(needs_regions(proxy_scale, 1.0));
        assert!(needs_regions(proxy_scale, 1.25));
    }
    assert!(!needs_regions(1.0, 1.0));
    assert!(!needs_regions(1.0, 8.0));
}

#[test]
fn native_image_and_clipped_callback_align_on_hidpi_displays() {
    for ppp in [1.0, 1.25, 1.5, 2.0] {
        let image = pixel_aligned(rect(-120.3, 31.7, 1031.0 / ppp, 601.0 / ppp), ppp);
        assert!((image.width() * ppp - 1031.0).abs() < 0.001);
        assert!((image.height() * ppp - 601.0).abs() < 0.001);
        let visible = pixel_aligned(image.intersect(rect(10.2, 40.5, 500.3, 300.7)), ppp);
        let origin = (visible.min - image.min) * ppp;
        for value in [
            origin.x,
            origin.y,
            visible.width() * ppp,
            visible.height() * ppp,
        ] {
            assert!((value - value.round()).abs() < 0.001);
        }
    }
}

#[test]
fn visible_tiles_cover_fractional_regions_and_clip_image_edges() {
    let visible = rect(510.5, 511.25, 521.0, 100.0);
    let tiles = visible_tiles(1031, 601, visible, TILE_EDGE);
    assert_eq!(tiles.len(), 6);
    let covers = |t: &Tile, x: u32, y: u32| {
        (t.x..t.x + t.width).contains(&x) && (t.y..t.y + t.height).contains(&y)
    };
    for (x, y) in (511..601).flat_map(|y| (510..1031).map(move |x| (x, y))) {
        let count = tiles.iter().filter(|t| covers(t, x, y)).count();
        assert_eq!(count, 1, "({x}, {y})");
    }
    for tile in tiles {
        let border = with_border(tile, 1031, 601);
        assert!(border.x <= tile.x, "{border:?}");
        assert!(border.y <= tile.y, "{border:?}");
        assert!(border.x + border.width <= 1031, "{border:?}");
        assert!(border.y + border.height <= 601, "{border:?}");
        assert!(
            border.width.max(border.height) <= TILE_EDGE + 2,
            "{border:?}"
        );
    }
    assert!(visible_tiles(10, 10, rect(11.0, 0.0, 2.0, 2.0), 512).is_empty());
    assert!(visible_tiles(10, 10, rect(0.0, 0.0, 0.0, 2.0), 512).is_empty());
    assert_eq!(
        visible_tiles(10, 10, rect(-10.0, -10.0, 30.0, 30.0), 512).len(),
        1
    );
}

#[test]
fn huge_regions_have_a_stable_bounded_center_first_working_set() {
    let visible = rect(0.0, 0.0, 10000.0, 10000.0);
    let tiles = visible_tiles(10000, 10000, visible, TILE_EDGE);
    assert_eq!(tiles.len(), CACHE_TILES);
    assert_eq!(tiles, visible_tiles(10000, 10000, visible, TILE_EDGE));
    assert!(
        tiles
            .iter()
            .map(|t| u64::from(with_border(*t, 10000, 10000).width)
                * u64::from(with_border(*t, 10000, 10000).height)
                * 8)
            .sum::<u64>()
            <= CACHE_BYTES as u64
    );
    assert!((tiles[0].x as f32 - visible.center().x).abs() <= TILE_EDGE as f32);
}

fn source(width: u32, height: u32, reverse: bool) -> Arc<DecodedImage> {
    Arc::new(DecodedImage {
        warnings: Vec::new(),
        buffer: ImageBuffer::new(
            width,
            height,
            (0..width * height)
                .map(|i| {
                    let x = (i % width) as f32 / width as f32;
                    let y = (i / width) as f32 / height as f32;
                    [
                        if reverse { 1.0 - x } else { x },
                        y,
                        if i % 2 == 0 { 0.8 } else { 0.01 },
                        [0.0, 0.25, 0.5, 1.0][i as usize % 4],
                    ]
                    .map(f16::from_f32)
                })
                .collect(),
        )
        .unwrap(),
        source_orientation: image::metadata::Orientation::NoTransforms,
        icc_profile: None,
        exif_bytes: None,
    })
}

/// What a frame shows: the `visible` source pixels of `image`, with `settings`.
#[derive(Clone, Copy)]
struct Scene<'a> {
    image: &'a Arc<DecodedImage>,
    visible: egui::Rect,
    settings: &'a BasicAdjustments,
}
fn scene<'a>(
    image: &'a Arc<DecodedImage>,
    visible: egui::Rect,
    settings: &'a BasicAdjustments,
) -> Scene<'a> {
    Scene {
        image,
        visible,
        settings,
    }
}

/// Poll the region worker until `scene` is fully refined.
fn refined(
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    scene: Scene<'_>,
) -> Vec<ViewportFrame> {
    let Scene {
        image,
        visible,
        settings,
    } = scene;
    let (width, height) = (image.buffer.width(), image.buffer.height());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let frames = regions.frames(updates, image, visible, settings);
        updates.flush();
        assert!(regions.error.is_none(), "{:?}", regions.error);
        if !regions.pending {
            let tiles = visible_tiles(width, height, visible, regions.edge);
            assert_eq!(frames.len(), tiles.len());
            return frames;
        }
        assert!(Instant::now() < deadline, "region worker timed out");
        regions.device.poll(wgpu::PollType::Poll).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A `size` viewport placed at `origin` in its render target.
#[derive(Clone, Copy)]
struct Viewport {
    size: (u32, u32),
    origin: (u32, u32),
}
impl Viewport {
    /// The whole render target, viewport and margin.
    fn extent(self) -> (u32, u32) {
        (self.size.0 + self.origin.0, self.size.1 + self.origin.1)
    }
    fn rect(self) -> [f32; 4] {
        let (x, y) = self.origin;
        let (width, height) = self.size;
        [x, y, width, height].map(|v| v as f32)
    }
    fn stride(self) -> u32 {
        (self.extent().0 * 4).div_ceil(256) * 256
    }
    /// The viewport's bytes from padded target rows.
    fn crop(self, mapped: &[u8]) -> Vec<u8> {
        let columns = self.origin.0 as usize * 4..(self.origin.0 + self.size.0) as usize * 4;
        mapped
            .chunks_exact(self.stride() as usize)
            .skip(self.origin.1 as usize)
            .take(self.size.1 as usize)
            .flat_map(|row| row[columns.clone()].iter().copied())
            .collect()
    }
}

/// A software device and renderer for one surface format.
struct Harness {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Arc<ViewportRenderer>,
    format: wgpu::TextureFormat,
}
impl Harness {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            renderer: Arc::new(ViewportRenderer::new(device, format).unwrap()),
            format,
        }
    }
    fn regions(&self) -> RegionPreview {
        RegionPreview::new(
            self.renderer.clone(),
            self.device.clone(),
            self.queue.clone(),
            egui::Context::default(),
        )
    }
    fn updates(&self) -> FrameUpdates {
        FrameUpdates::new(&self.device, &self.queue)
    }
    fn refined(
        &self,
        regions: &mut RegionPreview,
        updates: &mut FrameUpdates,
        scene: Scene<'_>,
    ) -> Vec<ViewportFrame> {
        refined(regions, updates, scene)
    }
    fn upload(&self, image: &DecodedImage) -> SourceTexture {
        self.renderer
            .upload(&self.device, &self.queue, &image.buffer)
            .unwrap()
    }
    fn upload_region(&self, image: &DecodedImage, tile: Tile) -> anyhow::Result<SourceTexture> {
        self.renderer
            .upload_region(&self.device, &self.queue, &image.buffer, tile)
    }
    /// Paint `frames` into a `size` viewport at `origin` and read it back.
    fn render(&self, size: (u32, u32), origin: (u32, u32), frames: &[ViewportFrame]) -> Vec<u8> {
        let viewport = Viewport { size, origin };
        self.renderer.set_viewport(&self.queue, viewport.rect());
        let (width, height) = viewport.extent();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("region test target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(viewport.stride()) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.paint(&texture, viewport, frames);
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(viewport.stride()),
                    rows_per_image: Some(height),
                },
            },
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
        self.read(&buffer, viewport)
    }
    /// An encoder that clears `target` and paints `frames` into the viewport.
    fn paint(
        &self,
        target: &wgpu::Texture,
        viewport: Viewport,
        frames: &[ViewportFrame],
    ) -> wgpu::CommandEncoder {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let [x, y, width, height] = viewport.rect();
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
        for frame in frames {
            self.renderer.paint(&mut pass, frame);
        }
        drop(pass);
        encoder
    }
    /// Wait for the submitted copy into `buffer`, then crop the viewport.
    fn read(&self, buffer: &wgpu::Buffer, viewport: Viewport) -> Vec<u8> {
        let (tx, rx) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                tx.send(result).unwrap();
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(30)),
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        let mapped = buffer.slice(..).get_mapped_range().unwrap();
        let result = viewport.crop(&mapped);
        drop(mapped);
        buffer.unmap();
        result
    }
    /// Untiled proxy-path frame of `scene`, drawn from `texture`.
    fn untiled(&self, texture: &SourceTexture, scene: Scene<'_>) -> ViewportFrame {
        let buffer = &scene.image.buffer;
        let (w, h) = (buffer.width() as f32, buffer.height() as f32);
        let visible = scene.visible;
        let uv = [
            visible.min.x / w,
            visible.min.y / h,
            visible.width() / w,
            visible.height() / h,
        ];
        self.renderer.frame(
            &self.device,
            texture,
            FrameDraw::filling(scene.settings, uv),
        )
    }
}

/// The region worker, driven by the test to inject failures without
/// depending on real memory exhaustion or thread timing.
struct Worker<'a> {
    gpu: &'a Harness,
    jobs: mpsc::Receiver<Request>,
    results: mpsc::SyncSender<super::TileResult>,
}
impl Worker<'_> {
    fn next(&self) -> Request {
        self.jobs.recv_timeout(Duration::from_secs(1)).unwrap()
    }
    fn complete(&self, job: Request) {
        let texture = self.gpu.upload_region(&job.source, job.border).unwrap();
        self.results
            .send((job.generation, job.tile, Ok(texture)))
            .unwrap();
    }
    fn fail(&self, job: &Request) {
        let error = Err("simulated allocation failure".into());
        self.results
            .send((job.generation, job.tile, error))
            .unwrap();
    }
}

/// Request the whole 33 x 17 recovery image and flush the frame updates.
fn recovery_frames(
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    image: &Arc<DecodedImage>,
) -> Vec<ViewportFrame> {
    let visible = rect(0.0, 0.0, 33.0, 17.0);
    let frames = regions.frames(updates, image, visible, &BasicAdjustments::default());
    updates.flush();
    frames
}

/// A 33 x 17 image refined in 16px tiles by a test-driven worker.
struct Recovery<'a> {
    regions: RegionPreview,
    updates: FrameUpdates,
    image: Arc<DecodedImage>,
    worker: Worker<'a>,
}
impl<'a> Recovery<'a> {
    fn new(gpu: &'a Harness) -> Self {
        let mut regions = gpu.regions();
        let (requests, jobs) = mpsc::sync_channel(1);
        let (results_tx, results) = mpsc::sync_channel(1);
        regions.requests = requests;
        regions.results = results;
        regions.edge = 16;
        Self {
            regions,
            updates: gpu.updates(),
            image: source(33, 17, false),
            worker: Worker {
                gpu,
                jobs,
                results: results_tx,
            },
        }
    }
    fn frames(&mut self) -> Vec<ViewportFrame> {
        recovery_frames(&mut self.regions, &mut self.updates, &self.image)
    }

    /// A failed tile does not stop the others; Retry frees the cache, clears
    /// failed tiles and invalidates the outstanding result without decoding
    /// the image, then requests the failed tile again.
    fn check_failed_tile_retry(&mut self) {
        self.frames();
        let first = self.worker.next();
        let failed_tile = first.tile;
        self.worker.fail(&first);
        self.frames();
        assert!(self.regions.error.is_some());
        assert!(self.regions.can_retry());
        let second = self.worker.next();
        assert_ne!(second.tile, failed_tile, "other tiles must keep refining");
        self.worker.complete(second);
        assert_eq!(self.frames().len(), 1);
        let old_pending = self.worker.next();
        // This is the Retry preview action.
        self.regions.reset();
        assert!(self.regions.error.is_none());
        assert!(self.regions.failed.is_empty());
        self.worker.complete(old_pending);
        assert!(self.frames().is_empty());
        let retried = self.worker.next();
        assert_eq!(retried.tile, failed_tile);
        assert_eq!(retried.generation, self.regions.generation);
        self.worker.complete(retried);
        assert_eq!(self.frames().len(), 1);
        assert!(!self.regions.can_retry());
        assert!(self.regions.error.is_none());
    }

    /// A full channel represents queued work, not a failed image. Its eventual
    /// result restores scheduling rather than permanently disabling refinement.
    fn check_full_channel_is_queued_work(&mut self) {
        self.regions.pending = false;
        self.frames();
        assert!(self.regions.pending);
        assert!(self.regions.error.is_none());
        let job = self.worker.next();
        self.worker.complete(job);
        self.frames();
        assert!(self.regions.error.is_none());
        assert!(self.regions.cache.len() >= 2);
    }

    /// A disconnected worker is reported as unavailable instead of hanging in
    /// the pending state or offering a tile retry that cannot restart it.
    fn check_disconnected_worker(self) {
        let Self {
            mut regions,
            mut updates,
            image,
            worker,
        } = self;
        drop(worker);
        recovery_frames(&mut regions, &mut updates, &image);
        assert!(!regions.pending);
        assert!(regions.error.is_some());
        assert!(!regions.can_retry());
    }
}

fn check_tile_failure_recovery(gpu: &Harness) {
    let mut recovery = Recovery::new(gpu);
    recovery.check_failed_tile_retry();
    recovery.check_full_channel_is_queued_work();
    recovery.check_disconnected_worker();
}

fn assert_bytes_close(actual: &[u8], expected: &[u8], context: &str) {
    assert_eq!(actual.len(), expected.len(), "{context}");
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (i32::from(*a) - i32::from(*b)).abs() <= 1,
            "{context}, byte {i}: tiled {a}, untiled {b}"
        );
    }
}

/// At native scale each physical pixel must reproduce its source texel over
/// the checkerboard, even beside a high-contrast neighbor. `origin` is the
/// viewport origin used by the checkerboard.
fn assert_native_pixels(
    source: &DecodedImage,
    settings: &BasicAdjustments,
    shown: &[u8],
    origin: (usize, usize),
) {
    let width = source.buffer.width() as usize;
    for (i, (pixel, shown)) in source
        .buffer
        .pixels()
        .iter()
        .zip(shown.as_chunks::<4>().0)
        .enumerate()
    {
        let [r, g, b, alpha] = settings.pixel(pixel.map(f16::to_f32));
        let rgb = filter_core::color::rec2020_to_linear_srgb([r, g, b]);
        let (x, y) = (i % width + origin.0, i / width + origin.1);
        let checker = if (x / 12 + y / 12) % 2 == 0 {
            0.28
        } else {
            0.18
        };
        for (channel, linear) in rgb.iter().enumerate() {
            let composite = checker * (1.0 - alpha) + linear.clamp(0.0, 1.0) * alpha;
            let expected = (filter_core::color::linear_to_srgb(composite) * 255.0).round() as i32;
            assert!(
                (i32::from(shown[channel]) - expected).abs() <= 1,
                "native pixel {i}, channel {channel}: {} vs {expected}",
                shown[channel]
            );
        }
    }
}

/// A result requested for an old source is discarded by reset.
fn check_stale_source_is_discarded(regions: &mut RegionPreview, updates: &mut FrameUpdates) {
    let old = source(67, 37, false);
    let frames = regions.frames(
        updates,
        &old,
        rect(0.0, 0.0, 67.0, 37.0),
        &BasicAdjustments::default(),
    );
    assert!(frames.is_empty());
    assert!(regions.pending);
    regions.reset();
}

/// Tiled output matches the untiled path at native and fractional scales,
/// and panning or edits reuse cached tiles and their bind groups.
fn check_tiles_match_untiled_across_pans_and_edits(
    gpu: &Harness,
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    image: &Arc<DecodedImage>,
) {
    let texture = gpu.upload(image);
    let full = rect(0.0, 0.0, 67.0, 37.0);
    let mut bindings = Vec::new();
    for settings in [
        BasicAdjustments::default(),
        BasicAdjustments::exposure(1.25).unwrap(),
    ] {
        for (visible, size) in [(full, (67, 37)), (rect(14.25, 14.5, 51.5, 21.25), (97, 69))] {
            let frames = gpu.refined(regions, updates, scene(image, visible, &settings));
            let reference = gpu.untiled(&texture, scene(image, visible, &settings));
            let expected = gpu.render(size, (7, 9), &[reference]);
            let actual = gpu.render(size, (7, 9), &frames);
            assert_bytes_close(&actual, &expected, &format!("{:?} {visible:?}", gpu.format));
            if visible == full {
                assert_native_pixels(image, &settings, &actual, (7, 9));
            }
        }
        let current: Vec<_> = regions
            .cache
            .iter()
            .map(|c| (c.tile, c.frame.as_ref().unwrap().bind_group.clone()))
            .collect();
        if bindings.is_empty() {
            bindings = current;
        } else {
            assert_eq!(
                bindings, current,
                "panning and edits must reuse bind groups and their uniform buffers"
            );
        }
    }
    // Offscreen tiles survive panning and adjustment changes without uploads.
    assert_eq!(regions.cache.len(), 15);
    assert!(!regions.pending);
}

/// The compare split shows unedited source pixels left of a physical x
/// coordinate in tiled and untiled frames alike, with the edit to its right.
fn check_compare_split(
    gpu: &Harness,
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    image: &Arc<DecodedImage>,
) {
    let texture = gpu.upload(image);
    let full = rect(0.0, 0.0, 67.0, 37.0);
    let (size, origin) = ((67, 37), (7, 9));
    let neutral = BasicAdjustments::default();
    let edited = BasicAdjustments::exposure(1.25).unwrap();
    let before_frames = gpu.refined(regions, updates, scene(image, full, &neutral));
    let before = gpu.render(size, origin, &before_frames);
    let edited_frames = gpu.refined(regions, updates, scene(image, full, &edited));
    let after = gpu.render(size, origin, &edited_frames);
    assert_ne!(before, after, "the edit must be visible");
    let row = size.0 as usize * 4;
    // 30 image columns lie left of the split at physical x = origin + 30.
    let split = 30 * 4;
    gpu.renderer
        .set_before_until(&gpu.queue, (origin.0 + 30) as f32);
    let untiled = gpu.untiled(&texture, scene(image, full, &edited));
    for (name, frames) in [("tiled", edited_frames.as_slice()), ("untiled", &[untiled])] {
        let shown = gpu.render(size, origin, frames);
        for y in 0..size.1 as usize {
            let line = y * row..(y + 1) * row;
            let (left, right) = shown[line.clone()].split_at(split);
            let context = format!("{:?} {name} row {y}", gpu.format);
            assert_bytes_close(left, &before[line.start..line.start + split], &context);
            assert_bytes_close(right, &after[line.start + split..line.end], &context);
        }
    }
    gpu.renderer.set_before_until(&gpu.queue, f32::MAX);
    let original = gpu.render(size, origin, &edited_frames);
    assert_bytes_close(&original, &before, "whole original");
    assert_native_pixels(image, &neutral, &original, (7, 9));
    gpu.renderer.set_before_until(&gpu.queue, 0.0);
    assert_eq!(gpu.render(size, origin, &edited_frames), after);
}

/// Linear Rec.2020 pixels with known clipping: [white, black, mid-gray, red
/// that clips both ways, one channel highlighted, one channel shadowed,
/// transparent white, half-transparent white], repeated across `width`
/// (a multiple of 8) for two rows.
fn clipping_source(width: u32) -> Arc<DecodedImage> {
    let pixels = [
        [2.0, 2.0, 2.0, 1.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.18, 0.18, 0.18, 1.0],
        [1.0, 0.0, 0.0, 1.0],
        [0.9, 0.7, 0.7, 1.0],
        [0.5, 0.5, 0.0, 1.0],
        [2.0, 2.0, 2.0, 0.0],
        [2.0, 2.0, 2.0, 0.5],
    ];
    Arc::new(DecodedImage {
        warnings: Vec::new(),
        buffer: ImageBuffer::new(
            width,
            2,
            (0..width as usize * 2)
                .map(|i| pixels[i % 8].map(f16::from_f32))
                .collect(),
        )
        .unwrap(),
        source_orientation: image::metadata::Orientation::NoTransforms,
        icc_profile: None,
        exif_bytes: None,
    })
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
/// Overlay (shadows, highlights) combinations, in the order of
/// [`CLIPPING_EXPECTED`].
const FLAG_SETS: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];
/// Per [`clipping_source`] column: the expected pixel with each flag set;
/// `None` keeps the plain pixel.
const CLIPPING_EXPECTED: [[Option<[u8; 4]>; 8]; 4] = {
    const B: Option<[u8; 4]> = Some(BLUE);
    const R: Option<[u8; 4]> = Some(RED);
    const N: Option<[u8; 4]> = None;
    [
        [N; 8],
        [N, B, N, B, N, B, N, N],
        [R, N, N, R, R, N, N, R],
        [R, B, N, R, R, B, N, R],
    ]
};

fn pixel_of(bytes: &[u8], x: usize) -> [u8; 4] {
    bytes[x * 4..x * 4 + 4].try_into().unwrap()
}

/// A clipping source `width` pixels wide, shown whole at (7, 9).
struct ClipView<'a> {
    gpu: &'a Harness,
    image: Arc<DecodedImage>,
    texture: SourceTexture,
    width: u32,
}
impl<'a> ClipView<'a> {
    fn new(gpu: &'a Harness, width: u32) -> Self {
        let image = clipping_source(width);
        Self {
            gpu,
            texture: gpu.upload(&image),
            image,
            width,
        }
    }
    fn scene<'s>(&'s self, settings: &'s BasicAdjustments) -> Scene<'s> {
        scene(
            &self.image,
            rect(0.0, 0.0, self.width as f32, 2.0),
            settings,
        )
    }
    fn render(&self, frames: &[ViewportFrame]) -> Vec<u8> {
        self.gpu.render((self.width, 2), (7, 9), frames)
    }
    fn overlay(&self, (shadows, highlights): (bool, bool)) {
        let queue = &self.gpu.queue;
        self.gpu
            .renderer
            .set_clipping_overlay(queue, shadows, highlights);
    }
    /// Tiled and untiled frames of the whole image.
    fn frames(
        &self,
        regions: &mut RegionPreview,
        updates: &mut FrameUpdates,
        settings: &BasicAdjustments,
    ) -> [Vec<ViewportFrame>; 2] {
        let tiled = self.gpu.refined(regions, updates, self.scene(settings));
        let untiled = vec![self.gpu.untiled(&self.texture, self.scene(settings))];
        [tiled, untiled]
    }
}

/// Every pixel of the two `shown` rows is its column's expected overlay with
/// `FLAG_SETS[flags]`, or the `plain` pixel.
fn check_columns(shown: &[u8], plain: &[u8], flags: usize, context: &str) {
    let width = shown.len() / 8;
    let pixels = shown.as_chunks::<4>().0.iter();
    for (i, (shown, plain)) in pixels.zip(plain.as_chunks::<4>().0).enumerate() {
        let (x, y) = (i % width, i / width);
        let want = CLIPPING_EXPECTED[flags][x % 8].unwrap_or(*plain);
        let set = FLAG_SETS[flags];
        assert_eq!(*shown, want, "{context} {set:?} ({x},{y})");
    }
}

/// The overlay replaces exactly the flagged positive-alpha pixels with pure
/// red or blue, and disabled flags leave the output byte-identical.
fn check_overlay_flags(view: &ClipView, frames: &[ViewportFrame], context: &str) {
    view.overlay((false, false));
    let plain = view.render(frames);
    for (index, flags) in FLAG_SETS.into_iter().enumerate() {
        view.overlay(flags);
        check_columns(&view.render(frames), &plain, index, context);
    }
    view.overlay((false, false));
    assert_eq!(view.render(frames), plain, "{context} off again");
}

/// Overlay flags in tiles and on the untiled path, at one source width.
fn check_overlay_at_width(
    gpu: &Harness,
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    width: u32,
) {
    let view = ClipView::new(gpu, width);
    let [tiled, untiled] = view.frames(regions, updates, &BasicAdjustments::default());
    if width > 16 {
        assert!(tiled.len() > 1, "{} tile frames", tiled.len());
    }
    for (name, frames) in [("tiled", &tiled), ("untiled", &untiled)] {
        let context = format!("{:?} {width}px {name}", gpu.format);
        check_overlay_flags(&view, frames, &context);
    }
    // Tiling must not change a single byte, with every overlay combination.
    for flags in FLAG_SETS {
        view.overlay(flags);
        let (tiled, untiled) = (view.render(&tiled), view.render(&untiled));
        let format = gpu.format;
        assert_eq!(
            tiled, untiled,
            "{format:?} {width}px tiled equals untiled with {flags:?}"
        );
    }
    view.overlay((false, false));

    // The overlay tests the edited output: +3 EV pushes mid-gray to >= 1.
    let bright = BasicAdjustments::exposure(3.0).unwrap();
    let frames = view.frames(regions, updates, &bright);
    view.overlay((false, true));
    for (name, frames) in ["tiled", "untiled"].into_iter().zip(&frames) {
        let shown = view.render(frames);
        let mid_gray = shown.as_chunks::<4>().0.iter().skip(2).step_by(8);
        for (i, pixel) in mid_gray.enumerate() {
            let at = "brightened mid-gray";
            assert_eq!(*pixel, RED, "{:?} {width}px {name} {at} {i}", gpu.format);
        }
    }
    view.overlay((false, false));
}

/// The before side of a split, and the held original, are flagged from the
/// unedited source; the darkened edit side is not.
fn check_overlay_before_side(gpu: &Harness) {
    let view = ClipView::new(gpu, 8);
    let dark = BasicAdjustments::exposure(-3.0).unwrap();
    let frames = [gpu.untiled(&view.texture, view.scene(&dark))];
    gpu.renderer.set_before_until(&gpu.queue, (7 + 4) as f32);
    view.overlay((false, false));
    let plain = view.render(&frames);
    view.overlay((true, true));
    let shown = view.render(&frames);
    let pixel = |x| pixel_of(&shown, x);
    assert_eq!(pixel(0), RED, "before side flags the white");
    assert_eq!(pixel(1), BLUE, "before side flags the black");
    let edit_side = pixel_of(&plain, 4);
    assert_eq!(
        pixel(4),
        edit_side,
        "dark edit side is not highlight clipped"
    );
    assert_eq!(pixel(5), BLUE, "channel at black stays shadow clipped");
    gpu.renderer.set_before_until(&gpu.queue, 0.0);
    view.overlay((false, false));
}

/// The overlay replaces exactly the flagged positive-alpha pixels with pure
/// red or blue, in tiles and on the untiled path, and disabled flags leave the
/// output byte-identical. Flagging follows what each fragment shows.
fn check_clipping_overlay(gpu: &Harness, regions: &mut RegionPreview, updates: &mut FrameUpdates) {
    // One tile (8 wide) and several tiles (40 wide, edge 16).
    for width in [8u32, 40] {
        check_overlay_at_width(gpu, regions, updates, width);
    }
    check_overlay_before_side(gpu);
}

/// Tone curves are shared by every frame of the renderer: tiles and the
/// untiled proxy path both match the CPU reference once they are set.
fn check_tone_curves(
    gpu: &Harness,
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    image: &Arc<DecodedImage>,
) {
    let mut edit = filter_core::edit::EditState::default();
    edit.curves.master.0 = vec![[0.0, 0.05], [0.3, 0.2], [0.7, 0.85], [1.0, 1.0]];
    edit.curves.blue.0 = vec![[0.0, 0.0], [1.0, 0.7]];
    edit.tone.contrast = 0.3;
    edit.color.scalars.saturation = 0.2;
    let settings = BasicAdjustments::new(&edit).unwrap();
    gpu.renderer.set_adjustments(&gpu.queue, &settings).unwrap();
    let texture = gpu.upload(image);
    let full = rect(0.0, 0.0, 67.0, 37.0);
    let frames = gpu.refined(regions, updates, scene(image, full, &settings));
    let reference = gpu.untiled(&texture, scene(image, full, &settings));
    let expected = gpu.render((67, 37), (7, 9), &[reference]);
    let actual = gpu.render((67, 37), (7, 9), &frames);
    assert_bytes_close(&actual, &expected, &format!("{:?} curves", gpu.format));
    assert_native_pixels(image, &settings, &actual, (7, 9));
}

/// Views larger than the cache evict tiles and keep a stable working set.
fn check_cache_stays_bounded(
    gpu: &Harness,
    regions: &mut RegionPreview,
    updates: &mut FrameUpdates,
    large: &Arc<DecodedImage>,
) {
    regions.reset();
    let settings = BasicAdjustments::default();
    for view in [rect(0.0, 0.0, 257.0, 257.0), rect(180.0, 180.0, 77.0, 77.0)] {
        gpu.refined(regions, updates, scene(large, view, &settings));
        assert_eq!(regions.cache.len(), CACHE_TILES);
    }
    assert!(!regions.pending);
}

/// The source exceeds the granted texture limit on both axes. Compare against
/// an untiled reference on the unrestricted device.
fn check_texture_limited_tiles(gpu: &Harness, limited: &Harness, large: &Arc<DecodedImage>) {
    let mut regions = limited.regions();
    assert_eq!(regions.edge, 62);
    let mut updates = limited.updates();
    let visible = rect(60.25, 60.5, 128.5, 125.25);
    let settings = BasicAdjustments::exposure(-0.5).unwrap();
    let frames = limited.refined(&mut regions, &mut updates, scene(large, visible, &settings));
    let texture = gpu.upload(large);
    let reference = gpu.untiled(&texture, scene(large, visible, &settings));
    let expected = gpu.render((63, 61), (0, 0), &[reference]);
    let actual = limited.render((63, 61), (0, 0), &frames);
    assert_bytes_close(&actual, &expected, &format!("{:?} limited", gpu.format));
    let too_wide = Tile {
        x: 0,
        y: 0,
        width: 65,
        height: 1,
    };
    assert!(limited.upload_region(large, too_wide).is_err());
}

fn check_invalid_tile_uploads_fail(gpu: &Harness, image: &DecodedImage) {
    for tile in [
        Tile {
            x: 0,
            y: 0,
            width: 0,
            height: 1,
        },
        Tile {
            x: u32::MAX,
            y: 0,
            width: 2,
            height: 1,
        },
    ] {
        assert!(gpu.upload_region(image, tile).is_err());
    }
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn full_resolution_regions_match_untiled_and_reject_stale_uploads() {
    let (device, queue, limited_device, limited_queue) = pollster::block_on(async {
        let (device, queue) = filter_gpu::testing::software_device();
        let (limited_device, limited_queue) =
            filter_gpu::testing::software_device_with_limits(wgpu::Limits {
                max_texture_dimension_2d: 64,
                ..Default::default()
            });
        (device, queue, limited_device, limited_queue)
    });
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ] {
        let gpu = Harness::new(&device, &queue, format);
        let limited = Harness::new(&limited_device, &limited_queue, format);
        check_tile_failure_recovery(&gpu);
        let mut regions = gpu.regions();
        regions.edge = 16;
        let mut updates = gpu.updates();
        check_stale_source_is_discarded(&mut regions, &mut updates);
        let image = source(67, 37, true);
        check_tiles_match_untiled_across_pans_and_edits(&gpu, &mut regions, &mut updates, &image);
        check_compare_split(&gpu, &mut regions, &mut updates, &image);
        check_tone_curves(&gpu, &mut regions, &mut updates, &image);
        check_clipping_overlay(&gpu, &mut regions, &mut updates);
        let large = source(257, 257, false);
        check_cache_stays_bounded(&gpu, &mut regions, &mut updates, &large);
        check_texture_limited_tiles(&gpu, &limited, &large);
        check_invalid_tile_uploads_fail(&gpu, &image);
    }
}
