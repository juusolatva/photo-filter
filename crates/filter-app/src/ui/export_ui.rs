//! Export settings: format, per-format options and output size, captured
//! when the save dialog opens. The export job itself lives in `crate::export`.
use crate::export::{ExportFormat, ExportResize};
use eframe::egui;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportKind {
    #[default]
    Png,
    Jpeg,
    WebP,
    Tiff,
}

/// The export settings shown in the side panel.
#[derive(Default)]
pub struct ExportSettings {
    pub kind: ExportKind,
    pub jpeg: filter_io::JpegOptions,
    pub png: filter_io::PngOptions,
    pub webp: filter_io::WebPOptions,
    pub tiff: filter_io::TiffOptions,
    pub resize: ExportResize,
}
impl ExportSettings {
    /// The selected format with its options.
    pub fn format(&self) -> ExportFormat {
        match self.kind {
            ExportKind::Jpeg => ExportFormat::Jpeg(self.jpeg),
            ExportKind::Png => ExportFormat::Png(self.png),
            ExportKind::WebP => ExportFormat::WebP(self.webp),
            ExportKind::Tiff => ExportFormat::Tiff(self.tiff),
        }
    }
    /// Format, options and size controls; `source` is the open image's size,
    /// for the output dimensions preview.
    pub fn show(&mut self, ui: &mut egui::Ui, source: Option<(u32, u32)>) {
        self.format_controls(ui);
        ui.separator();
        self.size_controls(ui, source);
    }
    fn format_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Format");
            ui.selectable_value(&mut self.kind, ExportKind::Png, "PNG");
            ui.selectable_value(&mut self.kind, ExportKind::Jpeg, "JPEG");
            ui.selectable_value(&mut self.kind, ExportKind::WebP, "WebP");
            ui.selectable_value(&mut self.kind, ExportKind::Tiff, "TIFF");
        });
        match self.kind {
            ExportKind::Jpeg => {
                ui.add(egui::Slider::new(&mut self.jpeg.quality, 1..=100).text("Quality"));
                ui.horizontal(|ui| {
                    ui.label("Background");
                    ui.color_edit_button_srgb(&mut self.jpeg.background);
                });
                dither_checkbox(ui, &mut self.jpeg.dither_seed);
                ui.label("8-bit sRGB · flattened alpha");
            }
            ExportKind::WebP => {
                dither_checkbox(ui, &mut self.webp.dither_seed);
                ui.label("Lossless 8-bit sRGB · preserves alpha");
            }
            ExportKind::Tiff => {
                use filter_io::BitDepth::Eight;
                let options = &mut self.tiff;
                bit_depth_selector(ui, &mut options.bit_depth);
                if options.bit_depth == Eight {
                    dither_checkbox(ui, &mut options.dither_seed);
                }
                ui.label("sRGB · preserves alpha");
                ui.label("Uncompressed · camera metadata omitted");
            }
            ExportKind::Png => {
                use filter_io::BitDepth::Eight;
                let options = &mut self.png;
                bit_depth_selector(ui, &mut options.bit_depth);
                if options.bit_depth == Eight {
                    dither_checkbox(ui, &mut options.dither_seed);
                }
                ui.label("sRGB · preserves alpha");
            }
        }
    }
    fn size_controls(&mut self, ui: &mut egui::Ui, source: Option<(u32, u32)>) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Size");
            ui.selectable_value(&mut self.resize, ExportResize::Full, "Full");
            let long_edge = matches!(self.resize, ExportResize::LongEdge(_));
            if ui.selectable_label(long_edge, "Long edge").clicked() && !long_edge {
                self.resize = ExportResize::LongEdge(2048);
            }
            let percentage = matches!(self.resize, ExportResize::Percentage(_));
            if ui.selectable_label(percentage, "Percentage").clicked() && !percentage {
                self.resize = ExportResize::Percentage(50);
            }
        });
        match &mut self.resize {
            ExportResize::Full => {}
            ExportResize::LongEdge(edge) => {
                ui.add(egui::DragValue::new(edge).range(1..=u32::MAX).suffix(" px"));
                ui.label("Reduce only; smaller images retain their size.");
            }
            ExportResize::Percentage(percent) => {
                ui.add(egui::Slider::new(percent, 1..=100).suffix("%"));
            }
        }
        if let Some((source_width, source_height)) = source
            && let Ok((width, height)) = self.resize.dimensions(source_width, source_height)
        {
            ui.label(format!("Output: {width} × {height} px"));
        }
    }
}

fn dither_checkbox(ui: &mut egui::Ui, seed: &mut Option<u64>) {
    let mut dither = seed.is_some();
    if ui.checkbox(&mut dither, "Dither 8-bit output").changed() {
        *seed = dither.then_some(0);
    }
}

fn bit_depth_selector(ui: &mut egui::Ui, depth: &mut filter_io::BitDepth) {
    ui.horizontal(|ui| {
        ui.label("Bit depth");
        ui.selectable_value(depth, filter_io::BitDepth::Eight, "8-bit");
        ui.selectable_value(depth, filter_io::BitDepth::Sixteen, "16-bit");
    });
}
