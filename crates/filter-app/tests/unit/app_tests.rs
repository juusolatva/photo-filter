//! Headless app-shell checks: real egui frames on a software GPU with queued
//! input and dialog results. Native file dialogs are never opened.
use super::{DialogResult, PhotoApp};
use crate::export::{ExportFormat, ExportResize, ExportSpec};
use crate::ui::export_ui::ExportKind;
use eframe::egui;
use filter_core::{
    edit::EditState,
    preset::{Preset, Sections},
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Tall enough that the scrolling side panel paints every control.
const SCREEN: egui::Vec2 = egui::vec2(1280.0, 2000.0);
/// Inside the canvas: left of the 220-point side panel, between the bars.
const CANVAS_POINT: egui::Pos2 = egui::pos2(500.0, 1000.0);

fn render_state() -> egui_wgpu::RenderState {
    pollster::block_on(async {
        let (instance, adapter) = filter_gpu::testing::software_instance_and_adapter();
        let (device, queue) = filter_gpu::testing::app_device(&adapter);
        let target_format = wgpu::TextureFormat::Rgba8Unorm;
        let renderer = egui_wgpu::Renderer::new(&device, target_format, Default::default());
        egui_wgpu::RenderState {
            adapter: adapter.clone(),
            available_adapters: vec![adapter],
            instance,
            device,
            queue,
            target_format,
            renderer: Arc::new(egui::mutex::RwLock::new(renderer)),
        }
    })
}

#[derive(Debug)]
struct Dropped(PathBuf);
impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// A headless window: each frame runs the whole app against a fixed screen,
/// consuming queued input like eframe would.
struct Window {
    ctx: egui::Context,
    rs: egui_wgpu::RenderState,
    app: PhotoApp,
    events: Vec<egui::Event>,
    dropped: Vec<egui::DroppedFileHandle>,
}
impl Window {
    fn new(path: Option<PathBuf>) -> Self {
        let ctx = egui::Context::default();
        let rs = render_state();
        let app = PhotoApp::with_render_state(&ctx, &rs, path).unwrap();
        Self {
            ctx,
            rs,
            app,
            events: Vec::new(),
            dropped: Vec::new(),
        }
    }
    /// Run one frame and return every painted text.
    fn frame(&mut self) -> Vec<String> {
        self.frame_shapes()
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }
    /// Run one frame and return painted text with its bounds.
    fn frame_shapes(&mut self) -> Vec<(String, egui::Rect)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SCREEN)),
            events: std::mem::take(&mut self.events),
            dropped_files: std::mem::take(&mut self.dropped),
            ..Default::default()
        };
        let output = self.ctx.run_ui(input, |ui| self.app.show(ui, &self.rs));
        let text = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
        text
    }
    /// Bounds of a painted text, from a fresh frame.
    fn find(&mut self, line: &str) -> egui::Rect {
        let shapes = self.frame_shapes();
        shapes
            .iter()
            .find(|(text, _)| text == line)
            .unwrap_or_else(|| panic!("{line:?} is not painted: {shapes:?}"))
            .1
    }
    fn press(&mut self, pos: egui::Pos2, pressed: bool) {
        self.events.push(egui::Event::PointerMoved(pos));
        self.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    fn click_at(&mut self, pos: egui::Pos2, button: egui::PointerButton) {
        self.events.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.events.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
    }
    fn click(&mut self, line: &str) {
        let center = self.find(line).center();
        self.press(center, true);
        self.frame();
        self.press(center, false);
        self.frame();
    }
    /// Press and release a shortcut over two frames, as a keyboard would.
    fn shortcut(&mut self, modifiers: egui::Modifiers, key: egui::Key) {
        for pressed in [true, false] {
            self.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            });
            self.frame();
        }
    }
    /// Run frames until `done`, giving background decode/export/GPU work time.
    fn until(&mut self, what: &str, mut done: impl FnMut(&PhotoApp) -> bool) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let text = self.frame();
            if done(&self.app) {
                return text;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn loaded(&mut self) -> Vec<String> {
        self.until("image load", |app| !app.loading && app.source.is_some())
    }
    fn send(&mut self, result: DialogResult) {
        self.app.dialog_open = true;
        self.app.dialog_tx.send(result).unwrap();
        self.frame();
        assert!(!self.app.dialog_open, "a dialog result closes the dialog");
    }
    fn drop_file(&mut self, path: &Path) {
        self.dropped.push(Arc::new(Dropped(path.to_owned())));
    }
    /// A window showing a decoded `width` x `height` test image. Keep the
    /// directory alive for the rest of the test.
    fn with_image(width: u32, height: u32) -> (tempfile::TempDir, Self) {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("photo.png");
        write_image(&image, width, height);
        let mut window = Self::new(Some(image));
        window.loaded();
        (directory, window)
    }
    /// Idle past egui's 0.3 s multi-click window and its animations (60 fps
    /// frames), so later clicks start fresh and positions are final.
    fn settle(&mut self) {
        for _ in 0..30 {
            self.frame();
        }
    }
    fn undo(&mut self) {
        self.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    }
    fn redo(&mut self) {
        self.shortcut(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::Z,
        );
    }
    /// Drag from `start` by `step` per frame for `steps` frames, then release.
    /// While the pointer is held the edit stays pending and the undo history
    /// unchanged.
    fn drag(&mut self, start: egui::Pos2, step: egui::Vec2, steps: u32) {
        let could_undo = self.app.history.can_undo();
        self.press(start, true);
        self.frame();
        for i in 1..=steps {
            self.events
                .push(egui::Event::PointerMoved(start + step * i as f32));
            self.frame();
            assert!(self.app.edit_dirty, "a drag in progress is pending");
            assert_eq!(self.app.history.can_undo(), could_undo, "not yet a step");
        }
        // Let the slider catch up with the pointer before releasing it.
        self.frame();
        self.press(start + step * steps as f32, false);
        self.frame();
    }
    /// Press at `start`, move by `step` per frame for `steps` frames, release.
    fn pointer_drag(&mut self, start: egui::Pos2, step: egui::Vec2, steps: u32) {
        self.press(start, true);
        self.frame();
        for i in 1..=steps {
            self.events
                .push(egui::Event::PointerMoved(start + step * i as f32));
            self.frame();
        }
        self.press(start + step * steps as f32, false);
        self.frame();
    }
    /// Double-click at `pos` with the primary button.
    fn double_click(&mut self, pos: egui::Pos2) {
        self.click_at(pos, egui::PointerButton::Primary);
        self.click_at(pos, egui::PointerButton::Primary);
        self.frame();
    }
    /// The current renderer snapshot, which must be valid.
    fn adjustments(&self) -> &filter_core::cpu_eval::BasicAdjustments {
        self.app.adjustments.as_ref().unwrap()
    }
}

fn has(text: &[String], line: &str) -> bool {
    text.iter().any(|s| s == line)
}
fn write_image(path: &Path, width: u32, height: u32) {
    image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
            (x % 256) as u8,
            (y * 6 % 256) as u8,
            128,
            if x % 4 == 0 { 0 } else { 255 },
        ])
    })
    .save(path)
    .unwrap();
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn empty_window_invites_an_image() {
    let mut window = Window::new(None);
    let text = window.frame();
    assert!(has(&text, "Drop an image here"));
    assert!(has(&text, "Open a JPEG, PNG, WebP or TIFF to begin"));
    assert!(has(&text, "Basic adjustments"));
    assert!(has(&text, "Hover over the image"));
    assert!(window.app.source.is_none());
}

/// Scrolling over the canvas zooms around the pointer; dragging pans.
fn check_zoom_and_pan(window: &mut Window) {
    window.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 200.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    });
    for _ in 0..30 {
        window.events.push(egui::Event::PointerMoved(CANVAS_POINT));
        window.frame();
    }
    assert!(window.app.view.zoom > 1.0, "{:?}", window.app.view);
    let pan = window.app.view.pan;
    window.pointer_drag(CANVAS_POINT, egui::vec2(10.0, 0.0), 4);
    assert!(window.app.view.pan.x > pan.x, "{:?}", window.app.view);
}

fn regions(window: &Window) -> &crate::preview::RegionPreview {
    &window.app.preview.regions
}

/// 100% refines full-resolution tiles over the proxy; leaving it for Fit
/// draws the proxy alone again.
fn check_native_tiles(window: &mut Window) {
    assert_eq!(regions(window).drawn_tiles(), 0);
    window.app.view.native_pixels = true;
    window.until("full-resolution tiles", |app| {
        app.preview.regions.drawn_tiles() > 0 && !app.preview.regions.is_pending()
    });
    assert!(window.app.view.native_pixels);
    assert!(regions(window).error.is_none());
    // Cached tiles keep their frames, so check that no new tile is requested.
    let drawn = regions(window).drawn_tiles();
    window.app.view.fit();
    for _ in 0..5 {
        window.frame();
    }
    assert_eq!(regions(window).drawn_tiles(), drawn);
    assert!(!regions(window).is_pending());
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn loaded_image_supports_zoom_pan_native_pixels_and_probe() {
    // Wider than the 2048px proxy, so 100% refines full-resolution tiles.
    let (_directory, mut window) = Window::with_image(2100, 1050);
    let text = window.frame();
    let status = &window.app.status;
    assert!(
        status.ends_with("2100 × 1050 · preview 2048 × 1024"),
        "{status}"
    );
    assert!(has(&text, "Cursor color · source pixel"));
    assert!(window.app.preview.proxy_scale < 1.0);
    assert_eq!(
        window.app.preview.regions.drawn_tiles(),
        0,
        "Fit minifies, so only the area-filtered proxy is drawn"
    );

    // Hovering samples the source pixel under the pointer.
    window.events.push(egui::Event::PointerMoved(CANVAS_POINT));
    window.until("probe and histogram", |app| {
        !app.probe.is_pending() && !app.histogram.is_pending()
    });
    let text = window.frame();
    assert!(
        text.iter().any(|s| s.starts_with("Pixel (")),
        "probe readout: {text:?}"
    );

    check_zoom_and_pan(&mut window);
    check_native_tiles(&mut window);
}

/// Preset save results report success, failure and cancellation.
fn check_preset_save_results(window: &mut Window, saved: &Path) {
    window.send(DialogResult::PresetSave(Some(Ok(saved.to_owned()))));
    let status = |window: &Window| window.app.presets.status.clone();
    assert_eq!(status(window), format!("Saved preset {}", saved.display()));
    window.send(DialogResult::PresetSave(Some(Err("disk full".into()))));
    assert_eq!(status(window), "Could not save preset: disk full");
    window.send(DialogResult::PresetSave(None));
    assert_eq!(status(window), "Preset saving cancelled");
}

/// An export request for the current image, or `None` for a cancelled dialog.
fn export_request(path: Option<PathBuf>, app: &PhotoApp) -> Option<Box<ExportSpec>> {
    path.map(|path| {
        Box::new(ExportSpec {
            path,
            source: app.source.clone().unwrap(),
            adjustments: app.adjustments.clone().unwrap(),
            format: ExportFormat::Png(Default::default()),
            resize: ExportResize::Percentage(50),
        })
    })
}

/// A chosen path exports; an unsupported one fails to start; a cancelled
/// dialog changes nothing.
fn check_export_results(window: &mut Window, dir: &Path) {
    let exported = dir.join("out.png");
    let job = export_request(Some(exported.clone()), &window.app);
    window.send(DialogResult::Export(job));
    window.until("export", |app| app.export.is_none());
    assert_eq!(
        window.app.export_status,
        format!("Exported {}", exported.display())
    );
    assert_eq!(image::image_dimensions(&exported).unwrap(), (32, 16));

    let failed = |window: &Window| {
        window
            .app
            .export_status
            .starts_with("Could not start export:")
    };
    let job = export_request(Some(dir.join("out.txt")), &window.app);
    window.send(DialogResult::Export(job));
    assert!(window.app.export.is_none());
    assert!(failed(window), "{}", window.app.export_status);
    let job = export_request(None, &window.app);
    window.send(DialogResult::Export(job));
    assert!(failed(window), "{}", window.app.export_status);
}

/// Open results load the chosen image; only the latest of several queued
/// opens is applied, and a failed load keeps the image.
fn check_open_results(window: &mut Window, dir: &Path) {
    let second = dir.join("second.png");
    write_image(&second, 48, 24);
    window.send(DialogResult::Open(None));
    assert!(!window.app.loading);
    window.send(DialogResult::Open(Some(second)));
    assert!(window.app.loading);
    window.loaded();
    let status = &window.app.status;
    assert!(status.contains("48 × 24"), "{status}");

    let broken = dir.join("broken.png");
    std::fs::write(&broken, b"not a PNG").unwrap();
    window.app.open(dir.join("missing.png"));
    window.app.open(broken.clone());
    window.until("failed load", |app| !app.loading);
    let status = &window.app.status;
    let expected = format!("Could not open {}:", broken.display());
    assert!(status.starts_with(&expected), "{status}");
    assert!(window.app.source.is_some(), "a failed load keeps the image");
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn dialog_results_save_presets_export_and_open_images() {
    let (directory, mut window) = Window::with_image(64, 32);
    let dir = directory.path();
    check_preset_save_results(&mut window, &dir.join("look.pfpreset.json"));
    check_export_results(&mut window, dir);
    check_open_results(&mut window, dir);
}

/// A dropped preset loads without a file dialog.
fn check_dropped_preset(window: &mut Window, dir: &Path) {
    let mut edit = EditState::default();
    edit.calibration.exposure = 0.5;
    let preset = Preset::capture("Warm", &edit, &Sections::ALL).unwrap();
    let preset_path = dir.join("warm.pfpreset.json");
    filter_io::preset::write(&preset_path, &preset).unwrap();
    window.drop_file(&preset_path);
    let mut text = window.until("preset load", |app| {
        !app.dialog_open && app.presets.status.starts_with("Choose sections")
    });
    if !has(&text, "Loaded: Warm") {
        text = window.frame();
    }
    assert!(has(&text, "Loaded: Warm"), "{text:?}");
}

/// A dropped `.cube` loads as a LUT rather than failing as an image.
fn check_dropped_lut(window: &mut Window, dir: &Path) {
    let lut_path = dir.join("Film.CUBE");
    let mut cube = String::from("TITLE \"Dropped\"\nLUT_3D_SIZE 2\n");
    // Red varies fastest, then green, then blue.
    for i in 0..8 {
        cube.push_str(&format!("{} {} {}\n", i & 1, (i >> 1) & 1, (i >> 2) & 1));
    }
    std::fs::write(&lut_path, cube).unwrap();
    window.drop_file(&lut_path);
    window.until("LUT load", |app| {
        !app.dialog_open && app.edit.finishing.lut.cube().is_some()
    });
    let title = window.app.edit.finishing.lut.cube().unwrap().title();
    assert_eq!(title, "Dropped");
    assert!(window.app.source.is_some(), "the image stays open");
}

/// Each export format shows its own description and dither option.
fn check_export_format_panels(window: &mut Window) {
    // The TIFF-only line tells the TIFF controls apart from PNG's.
    let tiff_only = "Uncompressed · camera metadata omitted";
    for (kind, line) in [
        (ExportKind::Png, "sRGB · preserves alpha"),
        (ExportKind::Jpeg, "8-bit sRGB · flattened alpha"),
        (ExportKind::WebP, "Lossless 8-bit sRGB · preserves alpha"),
        (ExportKind::Tiff, tiff_only),
    ] {
        window.app.export_settings.kind = kind;
        let text = window.frame();
        assert!(has(&text, line), "{line}: {text:?}");
        assert_eq!(has(&text, tiff_only), kind == ExportKind::Tiff, "{text:?}");
    }
    // Each format's dither option follows its own bit depth, not the other's.
    let depth = |eight_bit| match eight_bit {
        true => filter_io::BitDepth::Eight,
        false => filter_io::BitDepth::Sixteen,
    };
    for (eight_bit, other) in [
        (ExportKind::Png, ExportKind::Tiff),
        (ExportKind::Tiff, ExportKind::Png),
    ] {
        let settings = &mut window.app.export_settings;
        settings.png.bit_depth = depth(eight_bit == ExportKind::Png);
        settings.tiff.bit_depth = depth(eight_bit == ExportKind::Tiff);
        settings.kind = eight_bit;
        assert!(has(&window.frame(), "Dither 8-bit output"), "{eight_bit:?}");
        window.app.export_settings.kind = other;
        assert!(!has(&window.frame(), "Dither 8-bit output"), "{other:?}");
    }

    window.app.export_settings.resize = ExportResize::LongEdge(16);
    let text = window.frame();
    assert!(has(&text, "Reduce only; smaller images retain their size."));
    assert!(has(&text, "Output: 16 × 8 px"));
    window.app.export_settings.resize = ExportResize::Percentage(50);
    assert!(has(&window.frame(), "Output: 32 × 16 px"));
}

/// Unsupported adjustments block preview and export with an explanation.
fn check_invalid_adjustments(window: &mut Window) {
    let mut invalid = EditState::default();
    invalid.calibration.exposure = f32::NAN;
    window.app.replace_edit(invalid);
    assert!(window.app.adjustments.is_err());
    let text = window.frame();
    assert!(has(&text, "Adjustments cannot be previewed"));
    let explained = text
        .iter()
        .any(|s| s.starts_with("Cannot preview these adjustments:"));
    assert!(explained, "{text:?}");
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn dropped_files_and_side_panel_states_render() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let image = dir.join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(None);
    window.drop_file(&image);
    window.loaded();

    check_dropped_preset(&mut window, dir);
    check_dropped_lut(&mut window, dir);
    check_export_format_panels(&mut window);
    check_invalid_adjustments(&mut window);

    // Dropping another image replaces the current one.
    let other = dir.join("other.png");
    write_image(&other, 20, 10);
    window.drop_file(&other);
    window.frame();
    assert!(window.app.loading);
    window.loaded();
    assert!(window.app.status.contains("20 × 10"));
    assert!(
        window.app.adjustments.is_ok(),
        "a new image resets the edit"
    );
}

/// Apply a full preset that sets saturation to 0.5, as one step.
fn apply_saturated_preset(window: &mut Window) {
    let mut warm = EditState::default();
    warm.color.scalars.saturation = 0.5;
    let preset = Preset::capture("Saturated", &warm, &Sections::ALL).unwrap();
    window.send(DialogResult::PresetLoad {
        generation: window.app.generation,
        result: Some(Ok(Box::new(preset))),
    });
    window.click("Apply selected sections");
    assert_eq!(window.app.edit.color.scalars.saturation, 0.5);
    assert_eq!(window.app.edit.calibration.exposure, 0.0, "full preset");
}

/// Ctrl+Z walks back one step at a time and refreshes the renderer snapshot;
/// both redo shortcuts and the Redo button step forward again.
fn check_undo_redo_walk(window: &mut Window, dragged: f32) {
    window.undo();
    assert_eq!(window.app.edit.calibration.exposure, dragged);
    assert_eq!(window.app.edit.color.scalars.saturation, 0.0);
    let expected = filter_core::cpu_eval::BasicAdjustments::new(&window.app.edit).unwrap();
    assert_eq!(
        format!("{:?}", window.app.adjustments),
        format!("{:?}", Ok::<_, filter_core::edit::ModelError>(expected))
    );
    window.click("Undo");
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.can_undo() && window.app.can_redo());
    window.redo();
    assert_eq!(window.app.edit.calibration.exposure, dragged);
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Y);
    assert_eq!(window.app.edit.color.scalars.saturation, 0.5);
    window.click("Undo");
    window.click("Redo");
    assert_eq!(window.app.edit.color.scalars.saturation, 0.5);
    assert!(!window.app.can_redo());
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn slider_drags_presets_and_shortcuts_form_undo_steps() {
    let (directory, mut window) = Window::with_image(64, 32);
    assert!(!window.app.can_undo() && !window.app.can_redo());

    // The exposure rail starts at the panel's content edge, in the label's row.
    let left = window.find("Basic adjustments").min.x;
    let row = window.find("Exposure EV").center().y;
    window.drag(egui::pos2(left + 30.0, row), egui::vec2(8.0, 0.0), 5);
    let dragged = window.app.edit.calibration.exposure;
    assert!(dragged != 0.0, "the drag changed exposure");
    assert!(!window.app.edit_dirty && window.app.history.can_undo());

    apply_saturated_preset(&mut window);
    check_undo_redo_walk(&mut window, dragged);

    // Reset is undoable too.
    window.click("Reset adjustments");
    assert_eq!(window.app.edit, EditState::default());
    window.click("Undo");
    assert_eq!(window.app.edit.color.scalars.saturation, 0.5);

    // Opening an image starts a fresh history.
    window.app.open(directory.path().join("photo.png"));
    window.loaded();
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.can_undo() && !window.app.can_redo());
    window.undo();
    assert_eq!(window.app.edit, EditState::default());
}

/// Turning the split on draws the divider on a physical pixel; dragging it
/// moves the split rather than panning. Returns the divider position.
fn check_split_drag(window: &mut Window) -> f32 {
    window.click("Before/after");
    let text = window.frame();
    assert_eq!(window.app.compare.split, Some(0.5));
    assert!(has(&text, "Before") && has(&text, "After"), "{text:?}");
    // Headless frames use one physical pixel per point.
    let divider = window.app.preview.before_until;
    assert!(divider > 0.0 && divider < SCREEN.x, "{divider}");
    assert_eq!(divider, divider.round(), "on a physical pixel boundary");

    let pan = window.app.view.pan;
    let start = egui::pos2(divider, CANVAS_POINT.y);
    window.pointer_drag(start, egui::vec2(-25.0, 0.0), 4);
    assert_eq!(window.app.view.pan, pan);
    let moved = window.app.preview.before_until;
    assert!(
        (moved - (divider - 100.0)).abs() <= 1.0,
        "{moved} vs {divider}"
    );
    assert!(window.app.compare.split.unwrap() < 0.5);
    moved
}

/// Whether the keyboard focus is on the widget at `pos`.
fn focused_at(window: &Window, pos: egui::Pos2) -> bool {
    window
        .ctx
        .memory(|m| m.focused())
        .and_then(|id| window.ctx.read_response(id))
        .is_some_and(|response| response.rect.contains(pos))
}

/// Tab until the keyboard focus reaches the widget at `pos`.
fn tab_to(window: &mut Window, pos: egui::Pos2) {
    for _ in 0..80 {
        if focused_at(window, pos) {
            return;
        }
        window.shortcut(egui::Modifiers::NONE, egui::Key::Tab);
    }
    assert!(focused_at(window, pos), "Tab reaches {pos:?}");
}

fn space(pressed: bool, repeat: bool) -> egui::Event {
    egui::Event::Key {
        key: egui::Key::Space,
        physical_key: None,
        pressed,
        repeat,
        modifiers: egui::Modifiers::NONE,
    }
}

/// Holding Space shows the original everywhere, and its presses do not click
/// a keyboard-focused button: Tab to Reset adjustments first (enabled because
/// the edit is not neutral).
fn check_space_shows_original(window: &mut Window, moved: f32) {
    let mut edit = EditState::default();
    edit.calibration.exposure = 1.0;
    window.app.replace_edit(edit.clone());
    window.frame();
    let reset = window.find("Reset adjustments").center();
    tab_to(window, reset);
    window.events.push(space(true, false));
    let text = window.frame();
    assert!(window.app.compare.held);
    assert_eq!(window.app.preview.before_until, f32::MAX);
    assert!(has(&text, "Before") && !has(&text, "After"), "{text:?}");
    // Held across frames, including key-repeat presses.
    window.events.push(space(true, true));
    window.frame();
    assert_eq!(window.app.preview.before_until, f32::MAX);
    window.events.push(space(false, false));
    window.frame();
    assert!(!window.app.compare.held);
    assert_eq!(window.app.preview.before_until, moved);
    assert_eq!(window.app.edit, edit, "Space did not click Reset");
    assert!(focused_at(window, reset));
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn before_after_split_drags_and_space_shows_the_original() {
    let (_directory, mut window) = Window::with_image(64, 32);
    assert_eq!(
        window.app.preview.before_until, 0.0,
        "edit shown everywhere"
    );
    let moved = check_split_drag(&mut window);
    check_space_shows_original(&mut window, moved);

    window.click("Before/after");
    let text = window.frame();
    assert_eq!(window.app.compare.split, None);
    assert_eq!(window.app.preview.before_until, 0.0);
    assert!(!has(&text, "After"));
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn clipping_overlay_checkboxes_and_j_toggle_view_state_only() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image.clone()));
    window.loaded();
    let state = |window: &Window| (window.app.clipping.shadows, window.app.clipping.highlights);
    window.frame();
    assert_eq!(state(&window), (false, false));
    assert_eq!(window.app.preview.clipping, Default::default());

    // J turns both on; with either off it turns both on again.
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    assert_eq!(state(&window), (true, true));
    assert!(window.app.preview.clipping.shadows && window.app.preview.clipping.highlights);
    window.click("Shadow clipping");
    assert_eq!(state(&window), (false, true));
    assert!(!window.app.preview.clipping.shadows);
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    assert_eq!(state(&window), (true, true));
    window.click("Highlight clipping");
    assert_eq!(state(&window), (true, false));
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    assert_eq!(state(&window), (false, false), "both on, then both off");

    // View state: no edit, no undo step, and it survives loading another image.
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.can_undo() && !window.app.can_redo());
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    window.app.open(image);
    window.loaded();
    window.frame();
    assert_eq!(state(&window), (true, true));
    assert!(!window.app.can_undo());

    // A focused text field keeps the key.
    for _ in 0..80 {
        if window.ctx.text_edit_focused() {
            break;
        }
        window.shortcut(egui::Modifiers::NONE, egui::Key::Tab);
    }
    assert!(window.ctx.text_edit_focused(), "Tab reaches a text field");
    window.shortcut(egui::Modifiers::NONE, egui::Key::J);
    assert_eq!(state(&window), (true, true), "J ignored while typing");
}

/// Press, OS key-repeat events (one in the same frame, more in later frames)
/// and release of `key`, as a held key produces.
fn hold(window: &mut Window, key: egui::Key) {
    let event = |pressed, repeat| egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat,
        modifiers: egui::Modifiers::NONE,
    };
    window.events.push(event(true, false));
    window.events.push(event(true, true));
    window.frame();
    for _ in 0..3 {
        window.events.push(event(true, true));
        window.frame();
    }
    window.events.push(event(false, false));
    window.frame();
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn holding_w_or_j_toggles_only_once() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    window.frame();
    let clipping = |window: &Window| (window.app.clipping.shadows, window.app.clipping.highlights);
    for expected in [(true, true), (false, false), (true, true)] {
        hold(&mut window, egui::Key::J);
        assert_eq!(clipping(&window), expected, "one toggle per held J");
    }
    for expected in [true, false, true] {
        hold(&mut window, egui::Key::W);
        assert_eq!(
            window.app.eyedropper.active, expected,
            "one toggle per held W"
        );
    }
}

#[path = "app_tests/color_panels.rs"]
mod color_panels;
#[path = "app_tests/lut_panel.rs"]
mod lut_panel;
#[path = "app_tests/panels.rs"]
mod panels;
#[path = "app_tests/white_balance.rs"]
mod white_balance;
