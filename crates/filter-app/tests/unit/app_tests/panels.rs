//! Side-panel editors: each drag, reset and load is one undo step.
use super::*;
use filter_core::edit::Finishing;

/// The tone curve plot mapping of curve coordinates to the screen.
fn curve_plot(window: &Window) -> impl Fn(f32, f32) -> egui::Pos2 + use<> {
    let plot = window.app.curve_ui.plot.expect("the curve plot is painted");
    move |x, y| {
        egui::pos2(
            plot.left() + x * plot.width(),
            plot.bottom() - y * plot.height(),
        )
    }
}

/// Dragging from the diagonal adds a point and moves it as one step.
/// Returns the master curve afterwards.
fn check_curve_drag(window: &mut Window) -> Vec<[f32; 2]> {
    let at = curve_plot(window);
    window.drag(at(0.5, 0.5), at(0.5, 0.55) - at(0.5, 0.5), 5);
    let master = window.app.edit.curves.master.0.clone();
    assert_eq!(master.len(), 3, "{master:?}");
    assert!((master[1][0] - 0.5).abs() < 0.01, "{master:?}");
    assert!((master[1][1] - 0.75).abs() < 0.01, "{master:?}");
    assert!(
        window.adjustments().curves().is_some(),
        "curves reach the renderer"
    );
    // Hovering the dragged point shows its input → output readout.
    let readout = format!(
        "Input {:.0} → output {:.0}",
        master[1][0] * 255.0,
        master[1][1] * 255.0
    );
    let text = window.frame();
    assert!(has(&text, &readout), "{readout}: {text:?}");
    master
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn tone_curve_editor_adds_moves_and_removes_points_as_undo_steps() {
    use filter_core::edit::Curve;
    let (_directory, mut window) = Window::with_image(64, 32);
    assert!(has(&window.frame(), "Tone curve"));
    let master = check_curve_drag(&mut window);
    let at = curve_plot(&window);

    // A click adds a point; a right-click removes it.
    window.click_at(at(0.25, 0.1), egui::PointerButton::Primary);
    assert_eq!(window.app.edit.curves.master.0.len(), 4);
    window.click_at(at(0.25, 0.1), egui::PointerButton::Secondary);
    assert_eq!(window.app.edit.curves.master.0, master);

    // Channel tabs edit their own curve.
    window.click("Red");
    window.click_at(at(0.5, 0.3), egui::PointerButton::Primary);
    assert_eq!(window.app.edit.curves.red.0.len(), 3);
    assert_eq!(window.app.edit.curves.master.0, master);
    window.click("Reset curve");
    assert_eq!(window.app.edit.curves.red, Curve::default());

    // Each gesture was one undo step.
    window.undo();
    assert_eq!(window.app.edit.curves.red.0.len(), 3, "reset undone");
    window.undo();
    let red = &window.app.edit.curves.red;
    assert_eq!(*red, Curve::default(), "red click undone");
    window.undo();
    window.undo();
    assert_eq!(window.app.edit.curves.master.0, master, "add/remove undone");
    window.undo();
    assert_eq!(window.app.edit, EditState::default(), "the drag undone");
    assert!(window.adjustments().curves().is_none());
}

/// A point on the slider track `offset` points left of `label`.
fn left_of(window: &mut Window, label: &str, offset: f32) -> egui::Pos2 {
    let label = window.find(label);
    egui::pos2(label.min.x - offset, label.center().y)
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn double_click_resets_basic_sliders_only_when_enabled() {
    // Without an image the Basic sliders are disabled and ignore double-clicks.
    let mut window = Window::new(None);
    window.app.edit.tone.contrast = 0.4;
    window.frame();
    let on_slider = left_of(&mut window, "Contrast", 60.0);
    window.double_click(on_slider);
    assert_eq!(window.app.edit.tone.contrast, 0.4);

    let (_directory, mut window) = Window::with_image(64, 32);
    window.app.edit.tone.contrast = 0.4;
    window.app.edit_changed();
    window.frame();
    let on_slider = left_of(&mut window, "Contrast", 60.0);
    window.double_click(on_slider);
    assert_eq!(window.app.edit.tone.contrast, 0.0);
    // One undo step: back to the value before the clicks, not the first click's.
    window.undo();
    assert_eq!(window.app.edit.tone.contrast, 0.4);

    // A single click well after an earlier step still records its own step.
    window.settle();
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.settle();
    let clicked = window.app.edit.tone.contrast;
    assert_ne!(clicked, 0.4, "the click moved the slider");
    window.undo();
    assert_eq!(window.app.edit.tone.contrast, 0.4);
}

fn vignette_active(window: &Window) -> bool {
    window.adjustments().vignette().is_some()
}

/// Opens the panel: neutral, so the reset button is disabled and does nothing.
fn open_vignette(window: &mut Window) {
    assert!(has(&window.frame(), "Vignette"));
    window.click("Vignette");
    for label in ["Amount", "Midpoint", "Roundness", "Feather"] {
        assert!(has(&window.frame(), label), "{label}");
    }
    assert!(!vignette_active(window));
    window.click("Reset vignette");
    assert!(!window.app.history.can_undo());
}

/// An amount drag is one undo step. Returns the dragged amount.
fn check_amount_drag(window: &mut Window) -> f32 {
    // The slider sits left of its "Amount" label and value box.
    let start = left_of(window, "Amount", 150.0);
    window.drag(start, egui::vec2(6.0, 0.0), 5);
    let dragged = window.app.edit.finishing.vignette_amount;
    assert!(dragged != 0.0, "the drag changed the amount");
    assert_eq!(window.app.edit.finishing.vignette_midpoint, 0.5);
    assert!(!window.app.edit_dirty && window.app.history.can_undo());
    assert!(vignette_active(window), "the vignette reaches the renderer");
    // Undo removes the whole drag in one step.
    window.undo();
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.history.can_undo());
    assert!(!vignette_active(window));
    window.redo();
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);
    dragged
}

fn amount(window: &Window) -> f32 {
    window.app.edit.finishing.vignette_amount
}
/// Double-clicking the slider returns it to zero. (egui's Slider senses drags
/// only, so this relies on `slider::double_clicked`.)
fn check_double_click_reset(window: &mut Window, dragged: f32) {
    // Settle so the drag release above does not join the clicks.
    window.settle();
    let on_slider = left_of(window, "Amount", 60.0);
    window.double_click(on_slider);
    assert_eq!(amount(window), 0.0);
    // egui moves the slider to the first click, but the reset folds that step
    // in: one undo returns to the value before the clicks.
    window.undo();
    assert_eq!(amount(window), dragged);
    window.redo();
    assert_eq!(amount(window), 0.0);
    window.undo();
    assert_eq!(amount(window), dragged);
}

/// Double-clicking the value box enters text editing and selects the text; it
/// must not reset the value under the edit.
fn check_value_box_double_click(window: &mut Window, dragged: f32) {
    window.settle();
    let text = crate::ui::mixer_ui::percent(f64::from(dragged));
    let value_box = window.find(&text).center();
    window.double_click(value_box);
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);
    for pressed in [true, false] {
        window.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        window.frame();
    }
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);
}

/// Reset vignette clears all four in one step; other Finishing values stay.
fn check_reset_vignette(window: &mut Window) {
    let finishing = &mut window.app.edit.finishing;
    finishing.vignette_amount = -0.5;
    finishing.vignette_midpoint = 0.2;
    finishing.vignette_roundness = 0.7;
    finishing.vignette_feather = 0.9;
    finishing.lut_strength = 0.4;
    window.app.edit_changed();
    window.frame();
    window.click("Reset vignette");
    let finishing = &window.app.edit.finishing;
    assert_eq!(finishing.vignette(), Finishing::default().vignette());
    assert_eq!(finishing.lut_strength, 0.4);
    assert!(!vignette_active(window));
    window.undo();
    assert_eq!(window.app.edit.finishing.vignette(), [-0.5, 0.2, 0.7, 0.9]);
    // The button is disabled again after resetting: a second click is a no-op.
    window.click("Reset vignette");
    window.click("Reset vignette");
    window.undo();
    assert_eq!(window.app.edit.finishing.vignette(), [-0.5, 0.2, 0.7, 0.9]);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn vignette_drags_and_resets_are_single_undo_steps() {
    let (_directory, mut window) = Window::with_image(64, 32);
    open_vignette(&mut window);
    let dragged = check_amount_drag(&mut window);
    check_double_click_reset(&mut window, dragged);
    check_value_box_double_click(&mut window, dragged);
    check_reset_vignette(&mut window);
}
