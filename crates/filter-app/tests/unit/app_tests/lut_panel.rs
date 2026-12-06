//! The Look (LUT) panel and presets carrying a LUT: each load, drag and
//! removal is one undo step, and identical LUTs share one payload.
use super::*;

fn cube_file(title: &str, invert: bool) -> Box<crate::ui::lut_ui::Loaded> {
    let mut text = format!("TITLE \"{title}\"\nLUT_3D_SIZE 2\n");
    // Red varies fastest, then green, then blue.
    for i in 0..8 {
        let v = [i & 1, (i >> 1) & 1, (i >> 2) & 1].map(|c| if invert { 1 - c } else { c });
        text.push_str(&format!("{} {} {}\n", v[0], v[1], v[2]));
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
fn loaded_cube(window: &Window) -> &Arc<filter_core::lut::CubeLut> {
    window.app.edit.finishing.lut.cube().unwrap()
}

/// Failures, cancellation and stale results leave the edit and history alone.
fn check_rejected_loads(window: &mut Window, generation: u64) {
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
    load_lut(window, generation - 1, cube_file("Stale", true));
    assert_eq!(window.app.edit, EditState::default());
    assert!(!window.app.can_undo());
    assert!(window.app.lut_ui.status.is_empty());
}

/// A load is one undo step and reaches the renderer snapshot; an identical
/// LUT interns (same Arc) without a new step.
fn check_load_and_intern(window: &mut Window, generation: u64) {
    load_lut(window, generation, cube_file("Film", true));
    window.frame();
    let loaded = loaded_cube(window).clone();
    assert_eq!(loaded.title(), "Film");
    assert!(window.adjustments().lut().is_some());
    assert!(window.app.history.can_undo() && !window.app.edit_dirty);
    assert_eq!(window.app.edit.finishing.lut_strength, 1.0);

    load_lut(window, generation, cube_file("Film", true));
    window.frame();
    assert!(Arc::ptr_eq(&loaded, loaded_cube(window)));
    assert!(!window.app.edit_dirty);
    window.click("Undo");
    assert_eq!(window.app.edit, EditState::default(), "one step undone");
    window.click("Redo");
    assert_eq!(loaded_cube(window).title(), "Film");
}

/// A strength drag is one step. Returns the dragged strength.
fn check_strength_drag(window: &mut Window) -> f32 {
    window.click("Look (LUT)");
    assert!(has(&window.frame(), "Film"));
    let left = window.find("Look (LUT)").min.x;
    let row = window.find("Strength %").center().y;
    window.drag(egui::pos2(left + 30.0, row), egui::vec2(-8.0, 0.0), 4);
    let strength = window.app.edit.finishing.lut_strength;
    assert!(strength < 1.0, "the drag lowered strength: {strength}");
    assert!(!window.app.edit_dirty);
    window.click("Undo");
    assert_eq!(window.app.edit.finishing.lut_strength, 1.0);
    assert!(window.app.edit.finishing.lut.cube().is_some());
    window.click("Redo");
    strength
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn lut_load_strength_remove_and_failures_are_single_undo_steps() {
    let (_directory, mut window) = Window::with_image(64, 32);
    let generation = window.app.generation;
    check_rejected_loads(&mut window, generation);
    check_load_and_intern(&mut window, generation);
    let strength = check_strength_drag(&mut window);

    // Remove clears the LUT and resets strength, as one step.
    window.click("Remove");
    assert_eq!(window.app.edit, EditState::default());
    assert!(window.adjustments().lut().is_none());
    window.click("Undo");
    assert_eq!(window.app.edit.finishing.lut_strength, strength);
    assert!(window.app.edit.finishing.lut.cube().is_some());
}

/// Load `preset` and apply all of its sections.
fn apply(window: &mut Window, preset: &Preset) {
    window.send(DialogResult::PresetLoad {
        generation: window.app.generation,
        result: Some(Ok(Box::new(preset.clone()))),
    });
    window.click("Apply selected sections");
}

#[test]
#[ignore = "requires a Vulkan/DX12/Metal software adapter"]
fn applying_a_preset_with_a_lut_is_one_step_and_interns_an_identical_lut() {
    let (_directory, mut window) = Window::with_image(64, 32);
    let mut look = EditState::default();
    look.finishing.lut = filter_core::lut::LutSlot::Cube(Arc::new(cube_file("Look", true).lut));
    look.finishing.lut_strength = 0.5;
    let preset = Preset::capture("Look", &look, &Sections::ALL).unwrap();
    let preset = Preset::from_json(&preset.to_json().unwrap()).unwrap();
    apply(&mut window, &preset);
    assert_eq!(window.app.edit, look);
    assert!(window.adjustments().lut().is_some());
    window.frame();
    assert!(window.app.history.can_undo());
    let applied = loaded_cube(&window).clone();

    // Applying it again shares the payload and records nothing new.
    apply(&mut window, &preset);
    window.frame();
    assert!(Arc::ptr_eq(&applied, loaded_cube(&window)));
    window.click("Undo");
    assert_eq!(window.app.edit, EditState::default(), "a single step");
}
