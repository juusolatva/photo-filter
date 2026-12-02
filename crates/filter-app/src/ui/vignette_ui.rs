//! Vignette section: amount, midpoint, roundness and feather of the crop-relative
//! Finishing vignette. The values live in `Finishing`, so every slider gesture is
//! one ordinary undo step.
use crate::ui::{lut_ui, mixer_ui};
use eframe::egui;
use filter_core::edit::Finishing;

/// One slider: label, range, text conversions and double-click default.
struct Spec {
    label: &'static str,
    hover: &'static str,
    range: (f32, f32),
    format: fn(f64) -> String,
    parse: fn(&str) -> Option<f64>,
    slot: fn(&mut Finishing) -> &mut f32,
}
const SPECS: [Spec; 4] = [
    Spec {
        label: "Amount",
        hover: "Negative darkens toward the corners (−100 reaches black); positive lightens them (+100 doubles linear light).",
        range: (-1.0, 1.0),
        format: mixer_ui::percent,
        parse: mixer_ui::parse_percent,
        slot: |f| &mut f.vignette_amount,
    },
    Spec {
        label: "Midpoint",
        hover: "Where the falloff is centred, from the image centre (0) to the corners (100).",
        range: (0.0, 1.0),
        format: lut_ui::percent,
        parse: lut_ui::parse_percent,
        slot: |f| &mut f.vignette_midpoint,
    },
    Spec {
        label: "Roundness",
        hover: "0 follows the image shape; +100 is a circle; −100 is a rounded rectangle.",
        range: (-1.0, 1.0),
        format: mixer_ui::percent,
        parse: mixer_ui::parse_percent,
        slot: |f| &mut f.vignette_roundness,
    },
    Spec {
        label: "Feather",
        hover: "Width of the transition: 0 is a narrow edge, 100 a gradual falloff.",
        range: (0.0, 1.0),
        format: lut_ui::percent,
        parse: lut_ui::parse_percent,
        slot: |f| &mut f.vignette_feather,
    },
];

/// Draw the four sliders and a reset button; returns whether the edit changed.
/// Double-clicking a slider returns it to its default.
pub fn show(ui: &mut egui::Ui, finishing: &mut Finishing) -> bool {
    let mut defaults = Finishing::default();
    let mut changed = false;
    for spec in &SPECS {
        changed |= slider(
            ui,
            spec,
            (spec.slot)(finishing),
            *(spec.slot)(&mut defaults),
        );
    }
    let neutral = finishing.vignette() == defaults.vignette();
    if ui
        .add_enabled(!neutral, egui::Button::new("Reset vignette"))
        .clicked()
    {
        finishing.reset_vignette();
        changed = true;
    }
    changed
}
fn slider(ui: &mut egui::Ui, spec: &Spec, value: &mut f32, default: f32) -> bool {
    let response = ui
        .add(
            egui::Slider::new(value, spec.range.0..=spec.range.1)
                .text(spec.label)
                .custom_formatter(|v, _| (spec.format)(v))
                .custom_parser(spec.parse)
                .update_while_editing(false),
        )
        .on_hover_text(spec.hover);
    let reset = crate::ui::slider::double_clicked(ui, &response) && *value != default;
    if reset {
        *value = default;
    }
    response.changed() || reset
}

#[cfg(test)]
#[path = "../../tests/unit/vignette_ui_tests.rs"]
mod tests;
