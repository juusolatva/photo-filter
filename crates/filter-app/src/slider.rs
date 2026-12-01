//! Slider helpers shared by the side-panel sections.
use eframe::egui;

/// Whether a slider was double-clicked this frame with the primary button.
/// egui 0.37's `Slider` senses drags only, so `Response::double_clicked` (which
/// needs a click) never fires for it; test the pointer over the response instead.
/// egui counts a double-click soon after an earlier click or drag release as a
/// triple-click, so that counts too. The response also covers the value box, and
/// double-clicking its text while typing a number must not reset the value under
/// the edit, so nothing fires while a text edit has focus. Disabled sliders do not
/// reset.
pub fn double_clicked(ui: &egui::Ui, response: &egui::Response) -> bool {
    let primary = egui::PointerButton::Primary;
    response.enabled()
        && response.contains_pointer()
        && !ui.ctx().text_edit_focused()
        && ui.input(|i| {
            i.pointer.button_double_clicked(primary) || i.pointer.button_triple_clicked(primary)
        })
}
