use super::status_text;
use eframe::egui;
use filter_core::{
    cpu_eval::BasicAdjustments,
    edit::{EditState, ModelError},
    preset::{MAX_LABEL_CHARS, Preset, PresetPatch, Sections},
};

pub enum Action {
    Load,
    Save(Box<Preset>),
    Apply(Box<EditState>),
}

pub struct PresetUi {
    imported: Option<Preset>,
    apply_sections: Sections,
    save_sections: Sections,
    // Retain author/tags when capturing an applied preset under a fresh identity.
    template: Option<Preset>,
    name: String,
    pub status: String,
}
impl Default for PresetUi {
    fn default() -> Self {
        Self {
            imported: None,
            apply_sections: Sections::default(),
            save_sections: Sections::ALL,
            template: None,
            name: "My preset".into(),
            status: String::new(),
        }
    }
}
impl PresetUi {
    pub fn finish_load(&mut self, same_image: bool, result: Option<Result<Box<Preset>, String>>) {
        if !same_image {
            self.status = "Preset load cancelled because another image was requested.".into();
            return;
        }
        match result {
            Some(Ok(preset)) => {
                self.apply_sections = available(&preset.patch);
                self.imported = Some(*preset);
                self.status =
                    "Choose sections, then apply. Unchecked sections stay unchanged.".into();
            }
            Some(Err(error)) => self.set_error("load preset", &error),
            None => self.status = "Preset loading cancelled".into(),
        }
    }

    /// Errors can quote text from the file, such as a repeated key.
    fn set_error(&mut self, action: &str, error: &str) {
        self.status = format!("Could not {action}: {}", status_text(error));
    }

    pub fn show(&mut self, ui: &mut egui::Ui, edit: &EditState, enabled: bool) -> Option<Action> {
        egui::CollapsingHeader::new("Presets")
            .default_open(true)
            .show(ui, |ui| {
                let action = ui
                    .add_enabled_ui(enabled, |ui| {
                        let load = ui.button("Load preset…").clicked().then_some(Action::Load);
                        let apply = self.loaded_controls(ui, edit);
                        let save = self.save_controls(ui, edit);
                        // At most one button is clicked per frame.
                        save.or(apply).or(load)
                    })
                    .inner;
                if !self.status.is_empty() {
                    ui.label(&self.status);
                }
                action
            })
            .body_returned
            .flatten()
    }

    /// Section choice and apply/close for an imported preset, if any.
    fn loaded_controls(&mut self, ui: &mut egui::Ui, edit: &EditState) -> Option<Action> {
        let preset = self.imported.as_ref()?;
        let mut action = None;
        ui.label(format!("Loaded: {}", preset.name));
        section_checkboxes(ui, &mut self.apply_sections, available(&preset.patch));
        if has_unknown_filters(&preset.patch) {
            ui.label("Unknown filters are preserved and skipped by the renderer.");
        }
        if ui
            .add_enabled(
                any(self.apply_sections),
                egui::Button::new("Apply selected sections"),
            )
            .clicked()
        {
            match prepare_apply(edit, preset, &self.apply_sections) {
                Ok(next) => {
                    self.name = preset.name.clone();
                    self.save_sections = available(&preset.patch);
                    self.template = Some(preset.clone());
                    self.status = format!("Applied {}", preset.name);
                    action = Some(Action::Apply(Box::new(next)));
                }
                Err(error) => self.set_error("apply", &error.0),
            }
        }
        if ui.button("Close loaded preset").clicked() {
            self.imported = None;
        }
        ui.separator();
        action
    }

    fn save_controls(&mut self, ui: &mut egui::Ui, edit: &EditState) -> Option<Action> {
        ui.label("Save current adjustments");
        ui.add(egui::TextEdit::singleline(&mut self.name).char_limit(MAX_LABEL_CHARS));
        ui.collapsing("Sections to save", |ui| {
            section_checkboxes(ui, &mut self.save_sections, Sections::ALL);
        });
        let can_save = !self.name.trim().is_empty() && any(self.save_sections);
        if !ui
            .add_enabled(can_save, egui::Button::new("Save preset…"))
            .clicked()
        {
            return None;
        }
        match capture(
            edit,
            &self.name,
            &self.save_sections,
            self.template.as_ref(),
        ) {
            Ok(preset) => Some(Action::Save(Box::new(preset))),
            Err(error) => {
                self.set_error("save", &error.0);
                None
            }
        }
    }
}

fn has_unknown_filters(patch: &PresetPatch) -> bool {
    patch.custom_stack.as_ref().is_some_and(|nodes| {
        nodes
            .iter()
            .any(|n| matches!(n.op, filter_core::pipeline::FilterOp::Unknown(_)))
    })
}

fn available(patch: &PresetPatch) -> Sections {
    Sections {
        calibration: patch.calibration.is_some(),
        tone: patch.tone.is_some(),
        curves: patch.curves.is_some(),
        color: patch.color.is_some(),
        detail: patch.detail.is_some(),
        finishing: patch.finishing.is_some(),
        custom_stack: patch.custom_stack.is_some(),
    }
}
fn any(sections: Sections) -> bool {
    sections != Sections::default()
}
// Exhaustive destructuring makes new model sections require a UI entry.
fn section_entries(sections: &mut Sections) -> [(&'static str, &mut bool); 7] {
    let Sections {
        calibration,
        tone,
        curves,
        color,
        detail,
        finishing,
        custom_stack,
    } = sections;
    [
        ("Calibration / white balance", calibration),
        ("Tone", tone),
        ("Curves", curves),
        ("Color", color),
        ("Detail", detail),
        ("Finishing", finishing),
        ("Custom stack", custom_stack),
    ]
}
fn section_checkboxes(ui: &mut egui::Ui, sections: &mut Sections, mut enabled: Sections) {
    for ((label, selected), (_, present)) in section_entries(sections)
        .into_iter()
        .zip(section_entries(&mut enabled))
    {
        ui.add_enabled(*present, egui::Checkbox::new(selected, label));
    }
}

fn prepare_apply(
    edit: &EditState,
    preset: &Preset,
    sections: &Sections,
) -> Result<EditState, ModelError> {
    let mut next = edit.clone();
    preset.apply_to(&mut next, sections)?;
    // An identical LUT keeps its `Arc`: no undo step, no GPU upload.
    next.finishing.lut = std::mem::take(&mut next.finishing.lut).interned(&edit.finishing.lut);
    // Keep the currently rendered edit intact if the selected effects cannot run.
    BasicAdjustments::new(&next).map_err(|error| {
        let unsupported = BasicAdjustments::unsupported(&next);
        if !unsupported.any() {
            return error;
        }
        ModelError(format!(
            "selected effects cannot be rendered yet ({}). Deselect unsupported sections and try again",
            section_names(unsupported)
        ))
    })?;
    Ok(next)
}

/// Names of the selected sections, in the checkbox order.
fn section_names(mut sections: Sections) -> String {
    section_entries(&mut sections)
        .into_iter()
        .filter(|(_, selected)| **selected)
        .map(|(name, _)| name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn capture(
    edit: &EditState,
    name: &str,
    sections: &Sections,
    template: Option<&Preset>,
) -> Result<Preset, ModelError> {
    let mut preset = Preset::capture(name.trim(), edit, sections)?;
    if let Some(template) = template {
        preset.author = template.author.clone();
        preset.tags = template.tags.clone();
    }
    Ok(preset)
}

#[cfg(test)]
#[path = "../../tests/unit/preset_ui_tests.rs"]
mod tests;
