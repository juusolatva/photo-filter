//! Slider helpers shared by the side-panel sections.
use eframe::egui;

/// Whether a slider was double-clicked this frame with the primary button.
/// egui 0.37's `Slider` senses drags only, so `Response::double_clicked` (which
/// needs a click) never fires for it; test the pointer over the response instead.
/// egui counts a double-click soon after an earlier click or drag release as a
/// triple-click, so that counts too. The response also covers the value box, and
/// double-clicking its text while typing a number must not reset the value under
/// the edit, so nothing fires while a text edit has focus. Disabled sliders do not
/// reset. A detected double-click is noted for [`take_reset`].
pub fn double_clicked(ui: &egui::Ui, response: &egui::Response) -> bool {
    let primary = egui::PointerButton::Primary;
    let clicked = response.enabled()
        && response.contains_pointer()
        && !ui.ctx().text_edit_focused()
        && ui.input(|i| {
            i.pointer.button_double_clicked(primary) || i.pointer.button_triple_clicked(primary)
        });
    if clicked {
        ui.ctx().data_mut(|d| d.insert_temp(reset_id(), true));
    }
    clicked
}

/// Whether `response` changed `value`, resetting it to zero first on a
/// [`double_clicked`] slider whose value is not already zero.
pub fn changed_or_reset(ui: &egui::Ui, response: &egui::Response, value: &mut f32) -> bool {
    let reset = double_clicked(ui, response) && *value != 0.0;
    if reset {
        *value = 0.0;
    }
    response.changed() || reset
}

/// The strip of `height` along the bottom of a slider whose track is `width`
/// wide, for painting a gradient under the track.
pub fn track_strip(response: &egui::Response, width: f32, height: f32) -> egui::Rect {
    let rect = response.rect;
    egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - height),
        egui::pos2(rect.left() + width, rect.bottom()),
    )
}

/// Whether a slider was double-clicked since the last call. egui moves a slider
/// to the first click, which settles as its own undo step before the reset; the
/// app uses this to fold that step into the reset.
pub fn take_reset(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(reset_id()))
        .unwrap_or(false)
}

fn reset_id() -> egui::Id {
    egui::Id::unique("slider-double-click-reset")
}

/// Typed percent (an optional trailing `%` is accepted) back to a fraction,
/// limited to `min..=max`. Non-finite input is rejected.
pub fn parse_percent(text: &str, min: f64, max: f64) -> Option<f64> {
    text.trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| (v / 100.0).clamp(min, max))
}
