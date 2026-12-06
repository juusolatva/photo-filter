//! Color panels (HSL mixer, color grading, channel mixer): each drag, preset
//! and reset is one undo step.
use super::*;
use filter_core::edit::{GradingWheel, HslBand};

/// Collapse the open sections above `section` so its controls fit the test
/// window, open it, and let the animations settle before reading positions.
fn open_lower_section(window: &mut Window, section: &str) {
    assert!(has(&window.frame(), section));
    window.click("Basic adjustments");
    window.click("Tone curve");
    window.settle();
    window.click(section);
    window.settle();
}

/// Drag right by 30 points from `start` in five steps, as one undo step.
fn drag_right(window: &mut Window, start: egui::Pos2) {
    window.drag(start, egui::vec2(6.0, 0.0), 5);
    assert!(!window.app.edit_dirty && window.app.history.can_undo());
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn color_mixer_drags_and_resets_are_single_undo_steps() {
    let (_directory, mut window) = Window::with_image(64, 32);
    open_lower_section(&mut window, "Color mixer (HSL)");
    // The first "Red" painted is the mixer's band row; its slider is one row below.
    let red = window.find("Red");
    drag_right(
        &mut window,
        egui::pos2(red.min.x + 40.0, red.center().y + 22.0),
    );
    let dragged = window.app.edit.color.hsl[0].hue;
    assert!(dragged != 0.0, "the drag changed the red hue");
    assert_eq!(window.app.edit.color.hsl[1], HslBand::default());
    let rows = window.adjustments().uniform_rows();
    assert_eq!(rows[15][0], 1.0, "the HSL flag reaches the renderer");

    // Per-channel reset, then undo.
    window.click("Reset hue");
    assert_eq!(window.app.edit, EditState::default());
    window.undo();
    assert_eq!(window.app.edit.color.hsl[0].hue, dragged);
    window.undo();
    assert_eq!(window.app.edit, EditState::default());

    // Reset HSL clears every band in one step; other color controls stay.
    window.app.edit.color.hsl[3].saturation = -0.5;
    window.app.edit.color.hsl[6].lightness = 0.4;
    window.app.edit.color.scalars.vibrance = 0.3;
    window.app.edit_changed();
    window.frame();
    window.click("Reset HSL");
    assert_eq!(window.app.edit.color.hsl, <[HslBand; 8]>::default());
    assert_eq!(window.app.edit.color.scalars.vibrance, 0.3);
    window.undo();
    assert_eq!(window.app.edit.color.hsl[3].saturation, -0.5);
    assert_eq!(window.app.edit.color.hsl[6].lightness, 0.4);
}

/// Select the highlights wheel tab. "Highlights" is also a tone slider; the
/// wheel tab is painted later.
fn select_highlights_wheel(window: &mut Window) {
    let tab = window
        .frame_shapes()
        .into_iter()
        .rev()
        .find(|(text, _)| text == "Highlights")
        .unwrap()
        .1;
    window.press(tab.center(), true);
    window.frame();
    window.press(tab.center(), false);
    window.frame();
}

/// Reset grading clears every wheel and the balance in one step only.
fn check_reset_grading(window: &mut Window) {
    window.app.edit.color.grading[0].chroma = 0.5;
    window.app.edit.color.grading[1].lightness = -0.4;
    window.app.edit.color.scalars.grading_balance = 0.3;
    window.app.edit.color.scalars.vibrance = 0.3;
    window.app.edit_changed();
    window.frame();
    window.click("Reset grading");
    let color = &window.app.edit.color;
    assert_eq!(color.grading, <[GradingWheel; 3]>::default());
    assert_eq!(color.scalars.grading_balance, 0.0);
    assert_eq!(color.scalars.vibrance, 0.3);
    window.undo();
    assert_eq!(window.app.edit.color.grading[0].chroma, 0.5);
    assert_eq!(window.app.edit.color.scalars.grading_balance, 0.3);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn color_grading_drags_and_resets_are_single_undo_steps() {
    let (_directory, mut window) = Window::with_image(64, 32);
    open_lower_section(&mut window, "Color grading");
    select_highlights_wheel(&mut window);
    // The slider sits left of its "Chroma" label and value box.
    let chroma = window.find("Chroma");
    drag_right(
        &mut window,
        egui::pos2(chroma.min.x - 150.0, chroma.center().y),
    );
    let dragged = window.app.edit.color.grading[2].chroma;
    assert!(dragged != 0.0, "the drag changed highlights chroma");
    assert_eq!(window.app.edit.color.grading[0], GradingWheel::default());
    let rows = window.adjustments().uniform_rows();
    assert_eq!(rows[15][1], 1.0, "the grading flag reaches the renderer");

    // Per-wheel reset, then undo.
    window.click("Reset highlights");
    assert_eq!(window.app.edit, EditState::default());
    window.undo();
    assert_eq!(window.app.edit.color.grading[2].chroma, dragged);
    window.undo();
    assert_eq!(window.app.edit, EditState::default());

    check_reset_grading(&mut window);
}

/// The first three renderer rows: the channel mixer matrix.
fn mixer_rows(adjustments: &filter_core::cpu_eval::BasicAdjustments) -> [[f32; 4]; 3] {
    let rows = adjustments.uniform_rows();
    [rows[0], rows[1], rows[2]]
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn channel_mixer_monochrome_presets_and_uncheck_are_single_undo_steps() {
    let (_directory, mut window) = Window::with_image(64, 32);
    assert!(has(&window.frame(), "Channel mixer"));
    window.click("Channel mixer");
    window.click("Monochrome");
    assert!(window.app.edit.color.scalars.monochrome);
    // Switching on keeps the identity matrix: mono is exact luminance.
    assert_eq!(
        window.app.edit.color.scalars.channel_mixer,
        filter_core::color::IDENTITY
    );
    let [red, green, blue] = mixer_rows(window.adjustments());
    assert_eq!(red, green);
    assert_eq!(green, blue);

    window.click("Panchromatic");
    let weights = [0.30, 0.58, 0.12];
    assert_eq!(window.app.edit.color.scalars.channel_mixer, [weights; 3]);
    assert!(window.app.history.can_undo());

    // Unchecking with equal rows resets the matrix, as one step.
    window.click("Monochrome");
    assert!(!window.app.edit.color.scalars.monochrome);
    assert_eq!(
        window.app.edit.color.scalars.channel_mixer,
        filter_core::color::IDENTITY
    );
    let neutral = filter_core::cpu_eval::BasicAdjustments::default();
    assert_eq!(mixer_rows(window.adjustments()), mixer_rows(&neutral));
    window.undo();
    assert!(window.app.edit.color.scalars.monochrome);
    assert_eq!(window.app.edit.color.scalars.channel_mixer, [weights; 3]);

    // Reset channel mixer returns to the neutral edit in one step.
    window.click("Reset channel mixer");
    assert_eq!(window.app.edit, EditState::default());
    window.undo();
    assert!(window.app.edit.color.scalars.monochrome);
}
