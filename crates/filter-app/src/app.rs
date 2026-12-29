use crate::export::{ExportJob, ExportResult, ExportSpec};
use crate::history::History;
use crate::preview::Preview;
use crate::ui::channel_ui::ChannelUi;
use crate::ui::clipping::{self, ClippingOverlay};
use crate::ui::compare::Compare;
use crate::ui::curve_ui::CurveUi;
use crate::ui::export_ui::ExportSettings;
use crate::ui::eyedropper::Eyedropper;
use crate::ui::grading_ui::GradingUi;
use crate::ui::histogram_ui::HistogramUi;
use crate::ui::lut_ui::{Actions as LutActions, Loaded as LoadedLut, LutUi};
use crate::ui::mixer_ui::MixerUi;
use crate::ui::preset_ui::{Action as PresetAction, PresetUi};
use crate::ui::probe_ui::{ProbeUi, source_pixel};
use crate::ui::status_text;
use crate::view::{Canvas, ViewInput, ViewState};
use anyhow::Context as _;
use eframe::egui;
use filter_core::{
    ImageBuffer,
    cpu_eval::BasicAdjustments,
    edit::{EditState, ModelError},
    preset::Preset,
};
use filter_gpu::ViewportRenderer;
use filter_io::DecodedImage;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

/// A decoded image and its display-sized proxy.
struct Decoded {
    source: Arc<DecodedImage>,
    proxy: ImageBuffer,
}
type LoadResult = (u64, PathBuf, Result<Decoded, String>);

enum DialogResult {
    Open(Option<PathBuf>),
    PresetLoad {
        generation: u64,
        result: Option<Result<Box<Preset>, String>>,
    },
    PresetSave(Option<Result<PathBuf, String>>),
    LutLoad {
        generation: u64,
        result: Option<Result<Box<LoadedLut>, String>>,
    },
    /// Export settings captured when the save dialog opened; None = cancelled.
    Export(Option<Box<ExportSpec>>),
}

/// A basic adjustment slider (neutral at 0); double-click resets it. Typed values
/// apply once on Enter or focus loss, as one undo step.
fn basic_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    label: &str,
) -> bool {
    let response = ui.add(
        egui::Slider::new(value, range)
            .text(label)
            .update_while_editing(false),
    );
    crate::ui::slider::changed_or_reset(ui, &response, value)
}
/// Start the background decoder. Requests queued during a decode are coalesced
/// so only the newest one runs next, which bounds active work.
fn spawn_decoder(
    ctx: egui::Context,
    max_edge: u32,
) -> (mpsc::Sender<(u64, PathBuf)>, mpsc::Receiver<LoadResult>) {
    let (load_tx, jobs) = mpsc::channel::<(u64, PathBuf)>();
    let (results, load_rx) = mpsc::channel();
    crate::spawn_named("image-decoder", move || {
        while let Ok(mut job) = jobs.recv() {
            while let Ok(newer) = jobs.try_recv() {
                job = newer;
            }
            let (generation, path) = job;
            let result = filter_io::decode(&path)
                .map(|image| Decoded {
                    proxy: image.buffer.proxy(max_edge),
                    source: Arc::new(image),
                })
                .map_err(|e| format!("{e:#}"));
            if results.send((generation, path, result)).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    (load_tx, load_rx)
}
/// Whether Space is held for the original view. Consuming its presses also
/// keeps Space from clicking a focused button, such as Reset adjustments.
fn space_held(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::Space,
                    pressed: true,
                    ..
                }
            )
        });
        i.key_down(egui::Key::Space)
    })
}
/// The extension of `path`, lowercased.
fn lowercase_extension(path: &std::path::Path) -> Option<String> {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
}
/// Progress, cancellation and status of a running export.
fn export_progress(ui: &mut egui::Ui, export: &ExportJob) {
    ui.add(egui::ProgressBar::new(export.progress()).show_percentage());
    ui.label("Rendering and encoding captured adjustments");
    let cancelling = export.is_cancelling();
    if ui
        .add_enabled(!cancelling, egui::Button::new("Cancel export"))
        .clicked()
    {
        export.cancel();
    }
    if cancelling {
        ui.label("Cancelling…");
    }
}
/// Canvas input for this frame: drag and scroll only while over the canvas.
fn view_input(ctx: &egui::Context, response: &egui::Response, native_zoom: bool) -> ViewInput {
    ViewInput {
        native_zoom,
        drag: response.dragged().then(|| response.drag_delta()),
        scroll: if response.hovered() {
            ctx.input(|i| i.smooth_scroll_delta.y)
        } else {
            0.0
        },
        pointer: response.hover_pos(),
    }
}
/// A centered placeholder message on the empty canvas.
fn paint_message(ui: &egui::Ui, viewport: egui::Rect, message: &str) {
    ui.painter().text(
        viewport.center(),
        egui::Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(22.0),
        egui::Color32::GRAY,
    );
}
/// Where the image lies on the canvas this frame, for pointer mapping.
#[derive(Clone, Copy)]
struct CanvasImage {
    viewport: egui::Rect,
    image: egui::Rect,
    size: [u32; 2],
}
impl CanvasImage {
    fn pixel(self, pointer: Option<egui::Pos2>) -> Option<[u32; 2]> {
        source_pixel(pointer, self.viewport, self.image, self.size)
    }
}
fn header(title: &str) -> egui::CollapsingHeader<'_> {
    egui::CollapsingHeader::new(title)
}
fn open_header(title: &str) -> egui::CollapsingHeader<'_> {
    header(title).default_open(true)
}
/// Reserve fixed-height panel space for a readout painted later in the frame.
fn reserve(ui: &mut egui::Ui, height: f32) -> egui::Rect {
    ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    )
    .0
}

const UNDO: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
const REDO: egui::KeyboardShortcut = egui::KeyboardShortcut::new(
    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    egui::Key::Z,
);
const REDO_ALT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);

pub struct PhotoApp {
    source: Option<Arc<DecodedImage>>,
    preview: Preview,
    histogram: HistogramUi,
    probe: ProbeUi,
    load_tx: mpsc::Sender<(u64, PathBuf)>,
    load_rx: mpsc::Receiver<LoadResult>,
    dialog_tx: mpsc::Sender<DialogResult>,
    dialog_rx: mpsc::Receiver<DialogResult>,
    dialog_open: bool,
    generation: u64,
    loading: bool,
    status: String,
    edit: EditState,
    /// Changes not yet settled into `history`, e.g. during a slider drag.
    edit_dirty: bool,
    /// Input time of the latest recorded history step.
    last_commit: f64,
    history: History,
    adjustments: Result<BasicAdjustments, ModelError>,
    presets: PresetUi,
    curve_ui: CurveUi,
    /// LUT status and file name; the LUT itself is part of the edit.
    lut_ui: LutUi,
    /// Selected mixer tab; not part of the edit.
    mixer_ui: MixerUi,
    /// Selected grading wheel tab; not part of the edit.
    grading_ui: GradingUi,
    /// Channel mixer panel; stateless, kept for symmetry with the other sections.
    channel_ui: ChannelUi,
    view: ViewState,
    compare: Compare,
    /// Transient white-balance picker; not part of the edit.
    eyedropper: Eyedropper,
    /// Persists across image loads for the session; not part of the edit.
    clipping: ClippingOverlay,
    export: Option<ExportJob>,
    export_status: String,
    export_settings: ExportSettings,
}
impl PhotoApp {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> anyhow::Result<Self> {
        let rs = cc
            .wgpu_render_state
            .as_ref()
            .context("The wgpu renderer is not available")?;
        Self::with_render_state(&cc.egui_ctx, rs, path)
    }
    /// Construct against an existing context and device; tests use a headless
    /// context with a software adapter.
    fn with_render_state(
        egui_ctx: &egui::Context,
        rs: &egui_wgpu::RenderState,
        path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let renderer = Arc::new(
            ViewportRenderer::new(&rs.device, rs.target_format)
                .context("Could not create the viewport renderer")?,
        );
        let lut_cache = renderer.lut_cache();
        let max_edge = 2048.min(rs.device.limits().max_texture_dimension_2d);
        let (load_tx, load_rx) = spawn_decoder(egui_ctx.clone(), max_edge);
        let (dialog_tx, dialog_rx) = mpsc::channel();
        let mut app = Self {
            source: None,
            preview: Preview::new(renderer, rs, egui_ctx),
            histogram: HistogramUi::new(&rs.device, &lut_cache),
            probe: ProbeUi::new(&rs.device, &lut_cache),
            load_tx,
            load_rx,
            dialog_tx,
            dialog_rx,
            dialog_open: false,
            generation: 0,
            loading: false,
            status: "Open a JPEG, PNG, WebP or TIFF to begin".into(),
            edit: EditState::default(),
            edit_dirty: false,
            last_commit: f64::NEG_INFINITY,
            history: History::new(&EditState::default()),
            adjustments: Ok(BasicAdjustments::default()),
            presets: PresetUi::default(),
            curve_ui: CurveUi::default(),
            lut_ui: LutUi::default(),
            mixer_ui: MixerUi::default(),
            grading_ui: GradingUi::default(),
            channel_ui: ChannelUi,
            view: ViewState::default(),
            compare: Compare::default(),
            eyedropper: Eyedropper::default(),
            clipping: ClippingOverlay::default(),
            export: None,
            export_status: String::new(),
            export_settings: ExportSettings::default(),
        };
        if let Some(path) = path {
            app.open(path);
        }
        Ok(app)
    }
    /// Edit replacement refreshes the immutable renderer snapshot.
    fn replace_edit(&mut self, edit: EditState) {
        self.adjustments = BasicAdjustments::new(&edit);
        self.edit = edit;
    }
    fn open(&mut self, path: PathBuf) {
        self.generation += 1;
        self.loading = true;
        self.status = format!("Loading {}…", path.display());
        let _ = self.load_tx.send((self.generation, path));
    }
    /// Record pending edit changes as one undo step once no pointer button or
    /// key is held, so a slider drag or a held arrow key settles as one step.
    ///
    /// A slider double-click reset amends the step its first click settled
    /// moments earlier (within egui's double-click delay), so the reset undoes
    /// in one step to the value before the clicks.
    fn settle_history(&mut self, ctx: &egui::Context) {
        let (gesture, now) =
            ctx.input(|i| (i.pointer.any_down() || !i.keys_down.is_empty(), i.time));
        let delay = ctx.options(|o| o.input_options.max_double_click_delay);
        let reset = crate::ui::slider::take_reset(ctx);
        if self.edit_dirty && !gesture {
            if reset && now - self.last_commit <= delay {
                self.history.amend(&self.edit);
            } else if self.history.commit(&self.edit) {
                self.last_commit = now;
            }
            self.edit_dirty = false;
        }
    }
    fn can_undo(&self) -> bool {
        self.history.can_undo() || self.edit_dirty
    }
    fn can_redo(&self) -> bool {
        self.history.can_redo() && !self.edit_dirty
    }
    /// Undo or redo, first settling any unrecorded change as its own step.
    fn step_history(&mut self, redo: bool) {
        let edit = if redo {
            self.history.redo(&self.edit)
        } else {
            self.history.undo(&self.edit)
        };
        self.edit_dirty = false;
        self.last_commit = f64::NEG_INFINITY;
        if let Some(edit) = edit {
            self.replace_edit(edit);
        }
    }
    fn load_preset(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        if self.dialog_open {
            self.presets.status =
                "Finish the current file operation before loading a preset.".into();
            return;
        }
        if self.loading {
            self.presets.status = "Wait for the image to finish loading.".into();
            return;
        }
        if self.source.is_none() {
            self.presets.status = "Open an image before loading a preset.".into();
            return;
        }
        self.dialog_open = true;
        let generation = self.generation;
        let tx = self.dialog_tx.clone();
        let ctx = ctx.clone();
        self.presets.status = "Loading preset…".into();
        crate::spawn_named("preset-load", move || {
            let path = path.or_else(|| {
                rfd::FileDialog::new()
                    .add_filter("Photo Filter preset", &["json"])
                    .pick_file()
            });
            let result = path.map(|path| {
                filter_io::preset::read(&path)
                    .map(Box::new)
                    .map_err(|e| format!("{e:#}"))
            });
            let _ = tx.send(DialogResult::PresetLoad { generation, result });
            ctx.request_repaint();
        });
    }
    /// Load a `.cube` LUT from `path`, or from a file dialog when `None`.
    fn load_lut(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        if !self.can_load_into_image() {
            self.lut_ui.status = "Finish the current file operation before loading a LUT.".into();
            return;
        }
        self.dialog_open = true;
        let generation = self.generation;
        let tx = self.dialog_tx.clone();
        let ctx = ctx.clone();
        self.lut_ui.loading();
        crate::spawn_named("lut-load", move || {
            let path = path.or_else(|| {
                rfd::FileDialog::new()
                    .add_filter("Cube LUT", &["cube"])
                    .pick_file()
            });
            let result = path.map(|path| {
                filter_io::lut::read_cube(&path)
                    .map(|lut| {
                        let file_name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        Box::new(LoadedLut { lut, file_name })
                    })
                    .map_err(|e| format!("{e:#}"))
            });
            let _ = tx.send(DialogResult::LutLoad { generation, result });
            ctx.request_repaint();
        });
    }
    /// No file operation or decode is running and an image is open, so a
    /// preset or LUT can load into the current edit.
    fn can_load_into_image(&self) -> bool {
        !self.dialog_open && !self.loading && self.source.is_some()
    }
    fn save_preset(&mut self, ctx: &egui::Context, preset: Preset) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        self.presets.status = "Saving captured preset…".into();
        let tx = self.dialog_tx.clone();
        let ctx = ctx.clone();
        crate::spawn_named("preset-save", move || {
            let result = rfd::FileDialog::new()
                .add_filter("Photo Filter preset", &["json"])
                .set_file_name("edited.pfpreset.json")
                .save_file()
                .map(|path| {
                    filter_io::preset::write(&path, &preset)
                        .map(|()| path)
                        .map_err(|e| format!("{e:#}"))
                });
            let _ = tx.send(DialogResult::PresetSave(result));
            ctx.request_repaint();
        });
    }
    fn dialog(&mut self, ctx: &egui::Context) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let tx = self.dialog_tx.clone();
        let ctx = ctx.clone();
        crate::spawn_named("open-dialog", move || {
            let path = rfd::FileDialog::new()
                .add_filter("Images", &["jpg", "jpeg", "png", "webp", "tif", "tiff"])
                .pick_file();
            let _ = tx.send(DialogResult::Open(path));
            ctx.request_repaint();
        });
    }
    fn export_dialog(&mut self, ctx: &egui::Context) {
        if self.dialog_open || self.export.is_some() {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        let adjustments = match &self.adjustments {
            Ok(settings) => settings.clone(),
            Err(error) => {
                self.export_status = format!("Cannot export these adjustments: {error}");
                return;
            }
        };
        let format = self.export_settings.format();
        let resize = self.export_settings.resize;
        self.dialog_open = true;
        let tx = self.dialog_tx.clone();
        let ctx = ctx.clone();
        crate::spawn_named("export-dialog", move || {
            let path = rfd::FileDialog::new()
                .add_filter(format.label(), format.extensions())
                .set_file_name(format!("edited.{}", format.extension()))
                .save_file();
            let spec = path.map(|path| {
                Box::new(ExportSpec {
                    source,
                    adjustments,
                    path,
                    format,
                    resize,
                })
            });
            let _ = tx.send(DialogResult::Export(spec));
            ctx.request_repaint();
        });
    }
    fn handle_dialog(
        &mut self,
        result: DialogResult,
        ctx: &egui::Context,
        rs: &egui_wgpu::RenderState,
    ) {
        match result {
            DialogResult::Open(Some(path)) => self.open(path),
            DialogResult::Open(None) => {}
            DialogResult::PresetLoad { generation, result } => {
                self.presets
                    .finish_load(generation == self.generation, result);
            }
            DialogResult::LutLoad { generation, result } => {
                let same_image = generation == self.generation;
                if self
                    .lut_ui
                    .finish_load(same_image, result, &mut self.edit.finishing)
                {
                    self.edit_changed();
                }
            }
            DialogResult::PresetSave(result) => {
                self.presets.status = match result {
                    Some(Ok(path)) => format!("Saved preset {}", path.display()),
                    Some(Err(error)) => format!("Could not save preset: {}", status_text(&error)),
                    None => "Preset saving cancelled".into(),
                };
            }
            DialogResult::Export(Some(spec)) => self.start_export(*spec, ctx, rs),
            DialogResult::Export(None) => {}
        }
    }
    fn start_export(&mut self, spec: ExportSpec, ctx: &egui::Context, rs: &egui_wgpu::RenderState) {
        match ExportJob::start(rs.device.clone(), rs.queue.clone(), spec, ctx.clone()) {
            Ok(job) => {
                self.export = Some(job);
                self.export_status.clear();
            }
            Err(error) => self.export_status = format!("Could not start export: {error:#}"),
        }
    }
    fn poll_export(&mut self) {
        if let Some(result) = self.export.as_ref().and_then(ExportJob::try_result) {
            self.export = None;
            self.export_status = match result {
                ExportResult::Saved(path) => format!("Exported {}", path.display()),
                ExportResult::Cancelled => "Export cancelled".into(),
                ExportResult::Failed(error) => format!("Export failed: {error}"),
            };
        }
    }
    /// Apply decode results for the current generation; older ones are dropped.
    fn poll_loads(&mut self, rs: &egui_wgpu::RenderState) {
        while let Ok((generation, path, result)) = self.load_rx.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.loading = false;
            match result {
                Ok(decoded) => self.finish_load(rs, &path, decoded),
                Err(error) => self.status = format!("Could not open {}: {error}", path.display()),
            }
        }
    }
    fn finish_load(
        &mut self,
        rs: &egui_wgpu::RenderState,
        path: &std::path::Path,
        Decoded { source, proxy }: Decoded,
    ) {
        if let Err(error) = self.preview.replace_source(rs, &source.buffer, &proxy) {
            self.status = format!("Could not open {}: {error:#}", path.display());
            return;
        }
        self.histogram.reset();
        self.probe.reset();
        self.status = format!(
            "{} · {} × {} · preview {} × {}",
            path.display(),
            source.buffer.width(),
            source.buffer.height(),
            proxy.width(),
            proxy.height()
        );
        for warning in &source.warnings {
            self.status.push_str(" · ");
            self.status.push_str(warning);
        }
        self.source = Some(source);
        self.presets = PresetUi::default();
        self.lut_ui.reset();
        self.replace_edit(EditState::default());
        self.history = History::new(&self.edit);
        self.last_commit = f64::NEG_INFINITY;
        self.edit_dirty = false;
        self.view = ViewState::default();
        self.eyedropper.reset();
    }
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        self.handle_dropped_file(ctx);
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O)) {
            self.dialog(ctx);
        }
        // Holding Space shows the original.
        let keys_free = !ctx.text_edit_focused();
        self.compare.held = keys_free && self.source.is_some() && space_held(ctx);
        if keys_free {
            self.handle_edit_keys(ctx);
        }
    }
    /// Dropped presets and `.cube` LUTs load; any other dropped file opens as an
    /// image.
    fn handle_dropped_file(&mut self, ctx: &egui::Context) {
        let Some(path) = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .next()
        }) else {
            return;
        };
        match lowercase_extension(&path).as_deref() {
            Some("json") => self.load_preset(ctx, Some(path)),
            Some("cube") => self.load_lut(ctx, Some(path)),
            _ => self.open(path),
        }
    }
    /// Eyedropper, clipping overlay, undo and redo keys, used while no text
    /// field has focus.
    fn handle_edit_keys(&mut self, ctx: &egui::Context) {
        self.eyedropper.handle_keys(ctx, self.source.is_some());
        if crate::keys::consume_initial_press(ctx, clipping::TOGGLE_KEY) {
            self.clipping.toggle_all();
        }
        // Text fields keep their own undo; match Shift+Z before plain Z.
        if ctx.input_mut(|i| i.consume_shortcut(&REDO) || i.consume_shortcut(&REDO_ALT)) {
            self.step_history(true);
        } else if ctx.input_mut(|i| i.consume_shortcut(&UNDO)) {
            self.step_history(false);
        }
    }
    /// Returns whether 100% was clicked; the canvas applies it after layout.
    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> bool {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.dialog_open, egui::Button::new("Open image…"))
                .clicked()
            {
                self.dialog(ctx);
            }
            let undo = format!("Undo ({})", ctx.format_shortcut(&UNDO));
            if ui
                .add_enabled(self.can_undo(), egui::Button::new("Undo"))
                .on_hover_text(undo)
                .clicked()
            {
                self.step_history(false);
            }
            let redo = format!(
                "Redo ({} or {})",
                ctx.format_shortcut(&REDO),
                ctx.format_shortcut(&REDO_ALT)
            );
            if ui
                .add_enabled(self.can_redo(), egui::Button::new("Redo"))
                .on_hover_text(redo)
                .clicked()
            {
                self.step_history(true);
            }
            ui.separator();
            if ui.button("Fit").clicked() {
                self.view.fit();
            }
            let native_zoom = ui
                .add_enabled(self.source.is_some(), egui::Button::new("100%"))
                .on_hover_text("One source pixel per physical display pixel")
                .clicked();
            let split = self.compare.split.is_some();
            if ui
                .add_enabled(
                    self.source.is_some(),
                    egui::Button::selectable(split, "Before/after"),
                )
                .on_hover_text("Split view with a draggable divider · hold Space for the original")
                .clicked()
            {
                self.compare.split = (!split).then_some(Compare::DEFAULT_SPLIT);
            }
            ui.label("Scroll to zoom · drag to pan");
            if self.loading {
                ui.spinner();
            }
            native_zoom
        })
        .inner
    }
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.label(&self.status);
        if let Some(error) = &self.preview.regions.error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
            if self.preview.regions.can_retry() && ui.button("Retry preview").clicked() {
                // Release cached textures as well, so an allocation failure
                // can recover without reopening and decoding the image.
                self.preview.regions.reset();
            }
        }
    }
    /// Returns the reserved probe area, painted after the canvas computes
    /// this frame's cursor target.
    fn side_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rs: &egui_wgpu::RenderState,
    ) -> egui::Ui {
        let histogram_rect = reserve(ui, HistogramUi::HEIGHT);
        self.clipping.show(ui);
        let probe_rect = reserve(ui, ProbeUi::HEIGHT);
        let probe_panel = ui.new_child(egui::UiBuilder::new().max_rect(probe_rect));
        ui.separator();
        // Edit sections follow the processing order: white balance and channel
        // mixer, tone, tone curve, color (HSL, vibrance/saturation, grading),
        // LUT, then vignette. Basic stays first as the most used section.
        self.edit_section(ui, open_header("Basic adjustments"), Self::basic_controls);
        ui.separator();
        self.edit_section(ui, header("Channel mixer"), |app, ui| {
            app.channel_ui.show(ui, &mut app.edit.color.scalars)
        });
        ui.separator();
        self.edit_section(ui, open_header("Tone curve"), |app, ui| {
            app.curve_ui.show(ui, &mut app.edit.curves)
        });
        ui.separator();
        self.edit_section(ui, header("Color mixer (HSL)"), |app, ui| {
            app.mixer_ui.show(ui, &mut app.edit.color)
        });
        ui.separator();
        self.edit_section(ui, header("Color grading"), |app, ui| {
            app.grading_ui.show(ui, &mut app.edit.color)
        });
        ui.separator();
        self.lut_controls(ui, ctx);
        ui.separator();
        self.edit_section(ui, header("Vignette"), |app, ui| {
            crate::ui::vignette_ui::show(ui, &mut app.edit.finishing)
        });
        ui.separator();
        self.preset_controls(ui, ctx);
        ui.separator();
        egui::CollapsingHeader::new("Export")
            .default_open(true)
            .show(ui, |ui| {
                let source = self
                    .source
                    .as_ref()
                    .map(|s| (s.buffer.width(), s.buffer.height()));
                self.export_settings.show(ui, source);
                self.export_controls(ui, ctx);
            });
        self.histogram.refresh(
            &rs.device,
            &rs.queue,
            self.preview.texture.as_ref(),
            self.adjustments.as_ref().ok(),
        );
        self.histogram.show(ui, histogram_rect);
        probe_panel
    }
    /// Show a collapsible section whose body is enabled once an image is open.
    /// Returns the body's result, or the default while collapsed.
    fn section<T: Default>(
        &mut self,
        ui: &mut egui::Ui,
        header: egui::CollapsingHeader,
        body: impl FnOnce(&mut Self, &mut egui::Ui) -> T,
    ) -> T {
        let enabled = self.source.is_some();
        header
            .show(ui, |ui| {
                ui.add_enabled_ui(enabled, |ui| body(self, ui)).inner
            })
            .body_returned
            .unwrap_or_default()
    }
    /// A [`Self::section`] whose body reports whether it changed the edit.
    fn edit_section(
        &mut self,
        ui: &mut egui::Ui,
        header: egui::CollapsingHeader,
        body: impl FnOnce(&mut Self, &mut egui::Ui) -> bool,
    ) {
        if self.section(ui, header, body) {
            self.edit_changed();
        }
    }
    fn basic_controls(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = basic_slider(
            ui,
            &mut self.edit.calibration.exposure,
            -5.0..=5.0,
            "Exposure EV",
        );
        self.eyedropper.show(ui);
        for (label, value) in [
            ("Temperature", &mut self.edit.calibration.temperature),
            ("Tint", &mut self.edit.calibration.tint),
            ("Brightness", &mut self.edit.tone.brightness),
            ("Contrast", &mut self.edit.tone.contrast),
            ("Highlights", &mut self.edit.tone.highlights),
            ("Shadows", &mut self.edit.tone.shadows),
            ("Whites", &mut self.edit.tone.whites),
            ("Blacks", &mut self.edit.tone.blacks),
            ("Vibrance", &mut self.edit.color.scalars.vibrance),
            ("Saturation", &mut self.edit.color.scalars.saturation),
        ] {
            changed |= basic_slider(ui, value, -1.0..=1.0, label);
        }
        // Like every section's Reset, disabled while already neutral.
        let neutral = self.edit.basic_is_neutral();
        if ui
            .add_enabled(!neutral, egui::Button::new("Reset adjustments"))
            .clicked()
        {
            self.edit.reset_basic();
            changed = true;
        }
        changed
    }
    fn lut_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let can_load = !self.dialog_open && !self.loading;
        let actions: LutActions = self.section(ui, header("Look (LUT)"), |app, ui| {
            app.lut_ui.show(ui, &mut app.edit.finishing, can_load)
        });
        // Apply a change first so a same-frame Load starts from the refreshed snapshot.
        if actions.changed {
            self.edit_changed();
        }
        if actions.load {
            self.load_lut(ctx, None);
        }
    }
    /// Refresh the renderer snapshot after an in-place edit and mark it for
    /// the next undo step.
    fn edit_changed(&mut self) {
        self.adjustments = BasicAdjustments::new(&self.edit);
        self.edit_dirty = true;
    }
    fn preset_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self
            .presets
            .show(ui, &self.edit, self.can_load_into_image())
        {
            Some(PresetAction::Load) => self.load_preset(ctx, None),
            Some(PresetAction::Save(preset)) => self.save_preset(ctx, *preset),
            Some(PresetAction::Apply(edit)) => {
                self.replace_edit(*edit);
                self.edit_dirty = true;
            }
            None => {}
        }
    }
    fn can_export(&self) -> bool {
        let idle = !self.dialog_open && self.export.is_none();
        idle && self.source.is_some() && self.adjustments.is_ok()
    }
    fn export_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if ui
            .add_enabled(self.can_export(), egui::Button::new("Export…"))
            .clicked()
        {
            self.export_dialog(ctx);
        }
        if let Some(export) = &self.export {
            export_progress(ui, export);
        }
        if let Err(error) = &self.adjustments {
            ui.colored_label(
                egui::Color32::LIGHT_RED,
                format!("Cannot preview these adjustments: {error}"),
            );
        }
        if !self.export_status.is_empty() {
            ui.label(&self.export_status);
        }
    }
    /// Paints the image and returns the source pixel under the pointer.
    fn canvas(&mut self, ui: &mut egui::Ui, native_zoom: bool) -> Option<[u32; 2]> {
        let (viewport, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        ui.painter()
            .rect_filled(viewport, 0.0, egui::Color32::from_gray(24));
        let (Some(source), Ok(adjustments), true) = (
            &self.source,
            &self.adjustments,
            self.preview.texture.is_some(),
        ) else {
            let message = if self.source.is_some() {
                "Adjustments cannot be previewed"
            } else {
                "Drop an image here"
            };
            paint_message(ui, viewport, message);
            return None;
        };
        // Registered above the canvas, so dragging the divider does not pan.
        self.compare.interact(ui, viewport);
        let size = [source.buffer.width(), source.buffer.height()];
        let pixels_per_point = ui.ctx().pixels_per_point();
        let canvas = Canvas {
            viewport,
            pixels_per_point,
        };
        let placement = self.view.place(
            canvas,
            egui::vec2(size[0] as f32, size[1] as f32),
            view_input(ui.ctx(), &response, native_zoom),
        )?;
        self.preview.before_until = self.compare.before_until(viewport, pixels_per_point);
        self.preview.clipping = self.clipping;
        self.preview.paint(ui, placement, source, adjustments);
        self.compare.paint(ui, viewport);
        let canvas = CanvasImage {
            viewport,
            image: placement.image,
            size,
        };
        self.eyedropper_canvas(ui, &response, canvas);
        canvas.pixel(response.hover_pos())
    }
    /// While picking: show the hint and let a click (not a drag, which pans) on
    /// an image pixel set the white balance. The divider and the Space hold
    /// take precedence over the image.
    fn eyedropper_canvas(&mut self, ui: &egui::Ui, response: &egui::Response, canvas: CanvasImage) {
        if !self.eyedropper.active {
            return;
        }
        let scale = ui.ctx().pixels_per_point();
        let viewport = canvas.viewport;
        let target = |pointer: Option<egui::Pos2>| {
            canvas.pixel(
                pointer.filter(|p| !self.compare.held && !self.compare.grabs(viewport, scale, *p)),
            )
        };
        let hovered = target(response.hover_pos()).is_some();
        let clicked = response
            .clicked()
            .then(|| target(response.interact_pointer_pos()))
            .flatten();
        self.eyedropper.paint_hint(ui, viewport, hovered);
        if let Some(xy) = clicked {
            self.pick_white_balance(xy);
        }
    }
    /// Set Temperature and Tint from the source pixel as one undo step.
    fn pick_white_balance(&mut self, xy: [u32; 2]) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if let Some(balance) = self.eyedropper.pick(&source.buffer, xy) {
            self.edit.calibration.temperature = balance.temperature;
            self.edit.calibration.tint = balance.tint;
            self.edit_changed();
        }
    }
    fn schedule_repaint(&self, ctx: &egui::Context) {
        if self.loading || self.export.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.histogram.is_pending() || self.probe.is_pending() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}
impl eframe::App for PhotoApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let rs = frame.wgpu_render_state().expect("wgpu renderer configured");
        self.show(ui, rs);
    }
}
impl PhotoApp {
    /// One frame of the whole window.
    fn show(&mut self, ui: &mut egui::Ui, rs: &egui_wgpu::RenderState) {
        let ctx = ui.ctx().clone();
        while let Ok(result) = self.dialog_rx.try_recv() {
            self.dialog_open = false;
            self.handle_dialog(result, &ctx, rs);
        }
        self.poll_export();
        self.poll_loads(rs);
        // Settle gestures that ended with this frame's input before the
        // toolbar shows undo state; same-frame changes settle at the end.
        self.settle_history(&ctx);
        self.handle_shortcuts(&ctx);
        let native_zoom = egui::Panel::top("toolbar")
            .show(ui, |ui| self.toolbar(ui, &ctx))
            .inner;
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        let mut probe_panel = egui::Panel::right("adjustments")
            .default_size(220.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .show(ui, |ui| self.side_panel(ui, &ctx, rs))
                    .inner
            })
            .inner;
        let probe_coordinate = egui::CentralPanel::default()
            .show(ui, |ui| self.canvas(ui, native_zoom))
            .inner;
        self.probe.refresh(
            &rs.device,
            &rs.queue,
            self.source.as_ref().map(|s| &s.buffer),
            self.adjustments.as_ref().ok(),
            probe_coordinate,
        );
        self.probe.show(&mut probe_panel);
        self.settle_history(&ctx);
        let _ = rs.device.poll(wgpu::PollType::Poll);
        self.schedule_repaint(&ctx);
    }
}

#[cfg(test)]
#[path = "../tests/unit/app_tests.rs"]
mod tests;
