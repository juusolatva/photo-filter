use crate::snapshot::RenderSnapshot;
use eframe::egui;
use filter_core::{ImageBuffer, cpu_eval::BasicAdjustments, probe::ProbeSample};
use filter_gpu::{GpuProbe, ProbeRequest};

type Target = ([u32; 2], RenderSnapshot);
#[derive(Default)]
struct ProbeState {
    generation: u64,
    target: Option<Target>,
    submitted: Option<u64>,
    display: Option<ProbeSample>,
    error: Option<String>,
}
impl ProbeState {
    fn reset(&mut self) {
        self.generation += 1;
        self.target = None;
        self.submitted = None;
        self.display = None;
        self.error = None;
    }
    fn set_target(&mut self, target: Option<Target>) {
        if self.target != target {
            // Keep a current readback failure visible when the pointer moves to
            // Retry. Stale callbacks still cannot introduce an error.
            let error = self.error.take();
            self.reset();
            self.target = target;
            self.error = error;
        }
    }
    fn accept(&mut self, generation: u64, sample: Result<ProbeSample, String>) {
        if self.generation != generation || self.target.is_none() {
            return;
        }
        match sample {
            Ok(sample) => self.display = Some(sample),
            Err(error) => self.error = Some(error),
        }
    }
    /// The current target is not yet submitted and no error blocks it.
    fn wants_submit(&self) -> bool {
        self.submitted != Some(self.generation) && self.error.is_none()
    }
    fn retry(&mut self) {
        self.error = None;
        self.submitted = None;
    }
}

/// Map logical egui points through the same image rectangle used by the canvas.
/// This stays correct at any display scale; right/bottom edges are exclusive.
/// The probe measures the containing original pixel, not interpolated screen RGB.
pub fn source_pixel(
    pointer: Option<egui::Pos2>,
    viewport: egui::Rect,
    image: egui::Rect,
    size: [u32; 2],
) -> Option<[u32; 2]> {
    let p = pointer?;
    let mappable = image.is_finite() && image.is_positive() && !size.contains(&0);
    if !mappable || !contains_exclusive(viewport.intersect(image), p) {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let fraction = (f64::from(p[i]) - f64::from(image.min[i])) / f64::from(image.size()[i]);
        ((fraction * f64::from(size[i])).floor() as u32).min(size[i] - 1)
    }))
}

/// Whether `rect` contains `p`, excluding its right and bottom edges. Points
/// with a NaN coordinate are outside.
fn contains_exclusive(rect: egui::Rect, p: egui::Pos2) -> bool {
    (rect.left()..rect.right()).contains(&p.x) && (rect.top()..rect.bottom()).contains(&p.y)
}

/// The source pixel at `xy` with the snapshot to measure it under, or None
/// when anything is missing or `xy` lies outside `image`.
fn probe_request<'a>(
    image: Option<&ImageBuffer>,
    settings: Option<&'a BasicAdjustments>,
    xy: Option<[u32; 2]>,
) -> Option<ProbeRequest<'a>> {
    let (image, settings, xy) = (image?, settings?, xy?);
    let frame = [image.width(), image.height()];
    if xy[0] >= frame[0] || xy[1] >= frame[1] {
        return None;
    }
    let pixel = image.pixels()[xy[1] as usize * frame[0] as usize + xy[0] as usize];
    Some(ProbeRequest {
        pixel: pixel.map(|v| v.to_f32()),
        xy,
        frame,
        settings,
    })
}

pub struct ProbeUi {
    gpu: Result<GpuProbe, String>,
    state: ProbeState,
}
impl ProbeUi {
    pub const HEIGHT: f32 = 108.0;
    /// Shares `lut_cache` (the viewport's) so a loaded LUT uploads once.
    pub fn new(device: &wgpu::Device, lut_cache: &filter_gpu::LutCache) -> Self {
        Self {
            gpu: GpuProbe::with_lut_cache(device, lut_cache).map_err(|e| format!("{e:#}")),
            state: ProbeState::default(),
        }
    }
    pub fn reset(&mut self) {
        self.state.reset();
    }
    pub fn is_pending(&self) -> bool {
        self.gpu.as_ref().is_ok_and(GpuProbe::is_pending)
    }
    pub fn refresh(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: Option<&ImageBuffer>,
        settings: Option<&BasicAdjustments>,
        coordinate: Option<[u32; 2]>,
    ) {
        let request = probe_request(source, settings, coordinate);
        // Invalidate before collecting: old cursor/image/edit samples and errors
        // cannot appear under the current coordinates, even for a single frame.
        self.state
            .set_target(request.map(|r| (r.xy, RenderSnapshot::new(r.settings))));
        let Ok(gpu) = &mut self.gpu else {
            return;
        };
        for (generation, sample) in gpu.collect() {
            self.state
                .accept(generation, sample.map_err(|e| format!("{e:#}")));
        }
        let generation = self.state.generation;
        if let Some(request) = request.filter(|_| self.state.wants_submit())
            && gpu.try_submit(device, queue, request, generation)
        {
            self.state.submitted = Some(generation);
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.label("Cursor color · source pixel").on_hover_text(
            "Original pixel under the cursor, after adjustments and sRGB clipping. RGB/hex use nearest 8-bit sRGB; Oklab describes the same output color. Alpha is separate. No checkerboard, flattening or dithering. Coordinates start at (0, 0). This is not the interpolated/minified screen color."
        );
        if let Some(error) = self.gpu.as_ref().err().or(self.state.error.as_ref()) {
            ui.colored_label(egui::Color32::LIGHT_RED, "Color probe unavailable")
                .on_hover_text(error);
            if self.gpu.is_ok() && ui.button("Retry color probe").clicked() {
                self.state.retry();
                ui.ctx().request_repaint();
            }
            return;
        }
        let Some((xy, _)) = self.state.target else {
            ui.label("Hover over the image");
            return;
        };
        ui.small(format!("Pixel ({}, {})", xy[0], xy[1]));
        match self.state.display {
            Some(sample @ ProbeSample::Color { oklab, alpha, .. }) => {
                let [r, g, b] = sample.rgb8().unwrap();
                ui.monospace(format!("RGB {r:3} {g:3} {b:3}  #{r:02X}{g:02X}{b:02X}"));
                ui.monospace(format!(
                    "Oklab {:.3} {:+.3} {:+.3}",
                    oklab[0], oklab[1], oklab[2]
                ));
                ui.small(format!("Alpha {:.1}% · sRGB", alpha * 100.0));
            }
            Some(ProbeSample::Transparent) => {
                ui.label("Transparent · alpha 0%");
            }
            Some(ProbeSample::Invalid) => {
                ui.label("Invalid pixel · nonfinite color");
            }
            None => {
                ui.label("Updating…");
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/probe_ui_tests.rs"]
mod tests;
