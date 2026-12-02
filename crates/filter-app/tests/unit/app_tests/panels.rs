//! Side-panel editors: each drag, reset and load is one undo step.
use super::*;
use filter_core::edit::{Finishing, GradingWheel, HslBand};

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn tone_curve_editor_adds_moves_and_removes_points_as_undo_steps() {
    use filter_core::edit::Curve;
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    assert!(has(&window.frame(), "Tone curve"));
    let plot = window.app.curve_ui.plot.expect("the curve plot is painted");
    let at = |x: f32, y: f32| {
        egui::pos2(
            plot.left() + x * plot.width(),
            plot.bottom() - y * plot.height(),
        )
    };

    // Dragging from the diagonal adds a point and moves it as one step.
    window.press(at(0.5, 0.5), true);
    window.frame();
    for step in 1..=5 {
        window
            .events
            .push(egui::Event::PointerMoved(at(0.5, 0.5 + 0.05 * step as f32)));
        window.frame();
    }
    window.press(at(0.5, 0.75), false);
    window.frame();
    let master = window.app.edit.curves.master.0.clone();
    assert_eq!(master.len(), 3, "{master:?}");
    assert!((master[1][0] - 0.5).abs() < 0.01 && (master[1][1] - 0.75).abs() < 0.01);
    let adjustments = window.app.adjustments.as_ref().unwrap();
    assert!(adjustments.curves().is_some(), "curves reach the renderer");
    // Hovering the dragged point shows its input → output readout.
    let readout = format!(
        "Input {:.0} → output {:.0}",
        master[1][0] * 255.0,
        master[1][1] * 255.0
    );
    let text = window.frame();
    assert!(has(&text, &readout), "{readout}: {text:?}");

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
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.curves.red.0.len(), 3, "reset undone");
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(
        window.app.edit.curves.red,
        Curve::default(),
        "red click undone"
    );
    for _ in 0..2 {
        window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    }
    assert_eq!(window.app.edit.curves.master.0, master, "add/remove undone");
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit, EditState::default(), "the drag undone");
    assert!(window.app.adjustments.as_ref().unwrap().curves().is_none());
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn color_mixer_drags_and_resets_are_single_undo_steps() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    assert!(has(&window.frame(), "Color mixer (HSL)"));
    // Collapse the open sections above it so its controls fit the test window,
    // and let the collapse animations settle before reading positions.
    window.click("Basic adjustments");
    window.click("Tone curve");
    for _ in 0..30 {
        window.frame();
    }
    window.click("Color mixer (HSL)");
    for _ in 0..30 {
        window.frame();
    }
    // The first "Red" painted is the mixer's band row; its slider is one row below.
    let red = window.find("Red");
    let start = egui::pos2(red.min.x + 40.0, red.center().y + 22.0);
    window.press(start, true);
    window.frame();
    for step in 1..=5 {
        window.events.push(egui::Event::PointerMoved(
            start + egui::vec2(6.0 * step as f32, 0.0),
        ));
        window.frame();
        assert!(window.app.edit_dirty && !window.app.history.can_undo());
    }
    window.press(start + egui::vec2(30.0, 0.0), false);
    window.frame();
    let dragged = window.app.edit.color.hsl[0].hue;
    assert!(dragged != 0.0, "the drag changed the red hue");
    assert_eq!(window.app.edit.color.hsl[1], HslBand::default());
    assert!(!window.app.edit_dirty && window.app.history.can_undo());
    let rows = window.app.adjustments.as_ref().unwrap().uniform_rows();
    assert_eq!(rows[15][0], 1.0, "the HSL flag reaches the renderer");

    // Per-channel reset, then undo.
    window.click("Reset hue");
    assert_eq!(window.app.edit, EditState::default());
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.color.hsl[0].hue, dragged);
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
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
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.color.hsl[3].saturation, -0.5);
    assert_eq!(window.app.edit.color.hsl[6].lightness, 0.4);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn double_click_resets_basic_sliders_only_when_enabled() {
    // Without an image the Basic sliders are disabled and ignore double-clicks.
    let mut window = Window::new(None);
    window.app.edit.tone.contrast = 0.4;
    window.frame();
    let contrast = window.find("Contrast");
    let on_slider = egui::pos2(contrast.min.x - 60.0, contrast.center().y);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.frame();
    assert_eq!(window.app.edit.tone.contrast, 0.4);

    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    window.app.edit.tone.contrast = 0.4;
    window.app.edit_changed();
    window.frame();
    let contrast = window.find("Contrast");
    let on_slider = egui::pos2(contrast.min.x - 60.0, contrast.center().y);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.frame();
    assert_eq!(window.app.edit.tone.contrast, 0.0);
    // One undo step: back to the value before the clicks, not the first click's.
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.tone.contrast, 0.4);

    // A single click well after an earlier step still records its own step.
    for _ in 0..30 {
        window.frame();
    }
    window.click_at(on_slider, egui::PointerButton::Primary);
    for _ in 0..30 {
        window.frame();
    }
    let clicked = window.app.edit.tone.contrast;
    assert_ne!(clicked, 0.4, "the click moved the slider");
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.tone.contrast, 0.4);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn vignette_drags_and_resets_are_single_undo_steps() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    assert!(has(&window.frame(), "Vignette"));
    window.click("Vignette");
    for label in ["Amount", "Midpoint", "Roundness", "Feather"] {
        assert!(has(&window.frame(), label), "{label}");
    }
    assert!(
        window
            .app
            .adjustments
            .as_ref()
            .unwrap()
            .vignette()
            .is_none()
    );
    // Neutral: the reset button is disabled and does nothing.
    window.click("Reset vignette");
    assert!(!window.app.history.can_undo());

    // The slider sits left of its "Amount" label and value box.
    let amount = window.find("Amount");
    let start = egui::pos2(amount.min.x - 150.0, amount.center().y);
    window.press(start, true);
    window.frame();
    for step in 1..=5 {
        window.events.push(egui::Event::PointerMoved(
            start + egui::vec2(6.0 * step as f32, 0.0),
        ));
        window.frame();
        assert!(window.app.edit_dirty && !window.app.history.can_undo());
    }
    window.frame();
    window.press(start + egui::vec2(30.0, 0.0), false);
    window.frame();
    let dragged = window.app.edit.finishing.vignette_amount;
    assert!(dragged != 0.0, "the drag changed the amount");
    assert_eq!(window.app.edit.finishing.vignette_midpoint, 0.5);
    assert!(!window.app.edit_dirty && window.app.history.can_undo());
    assert!(
        window
            .app
            .adjustments
            .as_ref()
            .unwrap()
            .vignette()
            .is_some(),
        "the vignette reaches the renderer"
    );
    // Undo removes the whole drag in one step.
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.history.can_undo());
    assert!(
        window
            .app
            .adjustments
            .as_ref()
            .unwrap()
            .vignette()
            .is_none()
    );
    window.shortcut(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::Z,
    );
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);

    // Double-clicking the slider returns it to zero. (egui's Slider senses drags
    // only, so this relies on `slider::double_clicked`.)
    let amount = window.find("Amount");
    // Idle past egui's 0.3 s multi-click window (60 fps frames), so the drag
    // release above does not join the clicks.
    for _ in 0..30 {
        window.frame();
    }
    let on_slider = egui::pos2(amount.min.x - 60.0, amount.center().y);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.click_at(on_slider, egui::PointerButton::Primary);
    window.frame();
    assert_eq!(window.app.edit.finishing.vignette_amount, 0.0);
    // egui moves the slider to the first click, but the reset folds that step
    // in: one undo returns to the value before the clicks.
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);
    window.shortcut(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::Z,
    );
    assert_eq!(window.app.edit.finishing.vignette_amount, 0.0);
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.finishing.vignette_amount, dragged);

    // Double-clicking the value box enters text editing and selects the text; it
    // must not reset the value under the edit.
    for _ in 0..30 {
        window.frame();
    }
    let text = crate::ui::mixer_ui::percent(f64::from(dragged));
    let value_box = window.find(&text).center();
    window.click_at(value_box, egui::PointerButton::Primary);
    window.click_at(value_box, egui::PointerButton::Primary);
    window.frame();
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

    // Reset vignette clears all four in one step; other Finishing values stay.
    window.app.edit.finishing.vignette_amount = -0.5;
    window.app.edit.finishing.vignette_midpoint = 0.2;
    window.app.edit.finishing.vignette_roundness = 0.7;
    window.app.edit.finishing.vignette_feather = 0.9;
    window.app.edit.finishing.lut_strength = 0.4;
    window.app.edit_changed();
    window.frame();
    window.click("Reset vignette");
    assert_eq!(
        window.app.edit.finishing.vignette(),
        Finishing::default().vignette()
    );
    assert_eq!(window.app.edit.finishing.lut_strength, 0.4);
    assert!(
        window
            .app
            .adjustments
            .as_ref()
            .unwrap()
            .vignette()
            .is_none()
    );
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.finishing.vignette(), [-0.5, 0.2, 0.7, 0.9]);
    // The button is disabled again after resetting: a second click is a no-op.
    window.click("Reset vignette");
    window.click("Reset vignette");
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.finishing.vignette(), [-0.5, 0.2, 0.7, 0.9]);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn color_grading_drags_and_resets_are_single_undo_steps() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    assert!(has(&window.frame(), "Color grading"));
    // Collapse the open sections above it so its controls fit the test window,
    // and let the collapse animations settle before reading positions.
    window.click("Basic adjustments");
    window.click("Tone curve");
    for _ in 0..30 {
        window.frame();
    }
    window.click("Color grading");
    for _ in 0..30 {
        window.frame();
    }
    // "Highlights" is also a tone slider; the wheel tab is painted later.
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
    // The slider sits left of its "Chroma" label and value box.
    let chroma = window.find("Chroma");
    let start = egui::pos2(chroma.min.x - 150.0, chroma.center().y);
    window.press(start, true);
    window.frame();
    for step in 1..=5 {
        window.events.push(egui::Event::PointerMoved(
            start + egui::vec2(6.0 * step as f32, 0.0),
        ));
        window.frame();
        assert!(window.app.edit_dirty && !window.app.history.can_undo());
    }
    // Let the slider catch up with the pointer before releasing it.
    window.frame();
    window.press(start + egui::vec2(30.0, 0.0), false);
    window.frame();
    let dragged = window.app.edit.color.grading[2].chroma;
    assert!(dragged != 0.0, "the drag changed highlights chroma");
    assert_eq!(window.app.edit.color.grading[0], GradingWheel::default());
    assert!(!window.app.edit_dirty && window.app.history.can_undo());
    let rows = window.app.adjustments.as_ref().unwrap().uniform_rows();
    assert_eq!(rows[15][1], 1.0, "the grading flag reaches the renderer");

    // Per-wheel reset, then undo.
    window.click("Reset highlights");
    assert_eq!(window.app.edit, EditState::default());
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.color.grading[2].chroma, dragged);
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit, EditState::default());

    // Reset grading clears every wheel and the balance in one step only.
    window.app.edit.color.grading[0].chroma = 0.5;
    window.app.edit.color.grading[1].lightness = -0.4;
    window.app.edit.color.scalars.grading_balance = 0.3;
    window.app.edit.color.scalars.vibrance = 0.3;
    window.app.edit_changed();
    window.frame();
    window.click("Reset grading");
    assert_eq!(
        window.app.edit.color.grading,
        <[GradingWheel; 3]>::default()
    );
    assert_eq!(window.app.edit.color.scalars.grading_balance, 0.0);
    assert_eq!(window.app.edit.color.scalars.vibrance, 0.3);
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert_eq!(window.app.edit.color.grading[0].chroma, 0.5);
    assert_eq!(window.app.edit.color.scalars.grading_balance, 0.3);
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn channel_mixer_monochrome_presets_and_uncheck_are_single_undo_steps() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    assert!(has(&window.frame(), "Channel mixer"));
    window.click("Channel mixer");
    window.click("Monochrome");
    assert!(window.app.edit.color.scalars.monochrome);
    // Switching on keeps the identity matrix: mono is exact luminance.
    assert_eq!(
        window.app.edit.color.scalars.channel_mixer,
        filter_core::color::IDENTITY
    );
    let rows = *window.app.adjustments.as_ref().unwrap().uniform_rows();
    assert_eq!(rows[0], rows[1]);
    assert_eq!(rows[1], rows[2]);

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
    assert_eq!(
        window.app.adjustments.as_ref().unwrap().uniform_rows()[..3],
        {
            let neutral = *filter_core::cpu_eval::BasicAdjustments::default().uniform_rows();
            [neutral[0], neutral[1], neutral[2]]
        }
    );
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert!(window.app.edit.color.scalars.monochrome);
    assert_eq!(window.app.edit.color.scalars.channel_mixer, [weights; 3]);

    // Reset channel mixer returns to the neutral edit in one step.
    window.click("Reset channel mixer");
    assert_eq!(window.app.edit, EditState::default());
    window.shortcut(egui::Modifiers::COMMAND, egui::Key::Z);
    assert!(window.app.edit.color.scalars.monochrome);
}

fn cube_file(title: &str, invert: bool) -> Box<crate::ui::lut_ui::Loaded> {
    let mut text = format!("TITLE \"{title}\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                let v = [r, g, b].map(|c| if invert { 1 - c } else { c });
                text.push_str(&format!("{} {} {}\n", v[0], v[1], v[2]));
            }
        }
    }
    Box::new(crate::ui::lut_ui::Loaded {
        lut: filter_core::lut::parse_cube(text.as_bytes()).unwrap(),
        file_name: "look.cube".into(),
    })
}
fn load_lut(window: &mut Window, generation: u64, file: Box<crate::ui::lut_ui::Loaded>) {
    window.send(DialogResult::LutLoad {
        generation,
        result: Some(Ok(file)),
    });
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn lut_load_strength_remove_and_failures_are_single_undo_steps() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    let generation = window.app.generation;

    // Failures, cancellation and stale results leave the edit and history alone.
    window.send(DialogResult::LutLoad {
        generation,
        result: Some(Err("line 4: expected 3 values".into())),
    });
    assert_eq!(
        window.app.lut_ui.status,
        "Could not load LUT: line 4: expected 3 values"
    );
    window.send(DialogResult::LutLoad {
        generation,
        result: None,
    });
    load_lut(&mut window, generation - 1, cube_file("Stale", true));
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.can_undo());
    assert!(window.app.lut_ui.status.is_empty());

    // A load is one undo step and reaches the renderer snapshot.
    load_lut(&mut window, generation, cube_file("Film", true));
    window.frame();
    let loaded = window.app.edit.finishing.lut.cube().unwrap().clone();
    assert_eq!(loaded.title(), "Film");
    assert!(window.app.adjustments.as_ref().unwrap().lut().is_some());
    assert!(window.app.history.can_undo() && !window.app.edit_dirty);
    assert_eq!(window.app.edit.finishing.lut_strength, 1.0);

    // An identical LUT interns: same Arc, no new step.
    load_lut(&mut window, generation, cube_file("Film", true));
    window.frame();
    assert!(Arc::ptr_eq(
        &loaded,
        window.app.edit.finishing.lut.cube().unwrap()
    ));
    assert!(!window.app.edit_dirty);
    window.click("Undo");
    assert_eq!(window.app.edit, EditState::default(), "one step undone");
    window.click("Redo");
    assert_eq!(
        window.app.edit.finishing.lut.cube().unwrap().title(),
        "Film"
    );

    // A strength drag is one step.
    window.click("Look (LUT)");
    assert!(has(&window.frame(), "Film"));
    let left = window.find("Look (LUT)").min.x;
    let row = window.find("Strength %").center().y;
    let start = egui::pos2(left + 30.0, row);
    window.press(start, true);
    window.frame();
    for step in 1..=4 {
        let pos = start - egui::vec2(8.0 * step as f32, 0.0);
        window.events.push(egui::Event::PointerMoved(pos));
        window.frame();
        assert!(
            window.app.edit_dirty,
            "a drag in progress is not yet a step"
        );
    }
    window.press(start - egui::vec2(32.0, 0.0), false);
    window.frame();
    let strength = window.app.edit.finishing.lut_strength;
    assert!(strength < 1.0, "the drag lowered strength: {strength}");
    assert!(!window.app.edit_dirty);
    window.click("Undo");
    assert_eq!(window.app.edit.finishing.lut_strength, 1.0);
    assert!(window.app.edit.finishing.lut.cube().is_some());
    window.click("Redo");

    // Remove clears the LUT and resets strength, as one step.
    window.click("Remove");
    assert_eq!(window.app.edit, EditState::default());
    assert!(window.app.adjustments.as_ref().unwrap().lut().is_none());
    window.click("Undo");
    assert_eq!(window.app.edit.finishing.lut_strength, strength);
    assert!(window.app.edit.finishing.lut.cube().is_some());
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn applying_a_preset_with_a_lut_is_one_step_and_interns_an_identical_lut() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("photo.png");
    write_image(&image, 64, 32);
    let mut window = Window::new(Some(image));
    window.loaded();
    let mut look = EditState::default();
    look.finishing.lut = filter_core::lut::LutSlot::Cube(Arc::new(cube_file("Look", true).lut));
    look.finishing.lut_strength = 0.5;
    let preset = Preset::capture("Look", &look, &Sections::ALL).unwrap();
    let preset = Preset::from_json(&preset.to_json().unwrap()).unwrap();
    let apply = |window: &mut Window, preset: &Preset| {
        window.send(DialogResult::PresetLoad {
            generation: window.app.generation,
            result: Some(Ok(Box::new(preset.clone()))),
        });
        window.click("Apply selected sections");
    };
    apply(&mut window, &preset);
    assert_eq!(window.app.edit, look);
    assert!(window.app.adjustments.as_ref().unwrap().lut().is_some());
    window.frame();
    assert!(window.app.history.can_undo());
    let applied = window.app.edit.finishing.lut.cube().unwrap().clone();

    // Applying it again shares the payload and records nothing new.
    apply(&mut window, &preset);
    window.frame();
    assert!(Arc::ptr_eq(
        &applied,
        window.app.edit.finishing.lut.cube().unwrap()
    ));
    window.click("Undo");
    assert_eq!(window.app.edit, EditState::default(), "a single step");
}
