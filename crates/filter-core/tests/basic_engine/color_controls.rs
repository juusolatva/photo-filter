//! Color panel controls: the HSL mixer, color grading and the channel mixer.
use super::*;

#[test]
fn hsl_mixer_renders_and_flags_the_color_stage() {
    use filter_core::color::{linear_srgb_to_rec2020, rec2020_to_oklab};
    let mut edit = EditState::default();
    edit.color.hsl[3].saturation = -1.0;
    let green = BasicAdjustments::new(&edit).unwrap();
    let rows = green.uniform_rows();
    assert_eq!([rows[5][2], rows[15][0], rows[15][2]], [1.0, 1.0, 1.0]);
    assert_eq!(rows[5][3], 0.0, "no tone control is active");
    assert_eq!(rows[8][3], -1.0, "band 3 saturation");
    let rgb = linear_srgb_to_rec2020([0.0, 0.8, 0.0]);
    let out = green.pixel([rgb[0], rgb[1], rgb[2], 0.5]);
    let lab = rec2020_to_oklab([out[0], out[1], out[2]]);
    assert!(
        lab[1].hypot(lab[2]) < 2e-3,
        "the green band is removed: {lab:?}"
    );
    assert_eq!(out[3], 0.5);
    // Curves route the color stage through the post-curve round trip.
    edit.curves.master.0 = vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]];
    let curved = BasicAdjustments::new(&edit).unwrap();
    let out = curved.pixel([rgb[0], rgb[1], rgb[2], 1.0]);
    let lab = rec2020_to_oklab([out[0], out[1], out[2]]);
    assert!(lab[1].hypot(lab[2]) < 2e-3, "{lab:?}");
    // HSL alone does not turn on the tone round trip.
    assert_eq!(curved.uniform_rows()[5][3], 0.0);
}

#[test]
fn hsl_ranges_are_validated_and_unfinished_color_controls_stay_rejected() {
    let endpoints = [-1.0, 1.0];
    for value in endpoints {
        let mut edit = EditState::default();
        edit.color.hsl[7] = filter_core::edit::HslBand {
            hue: value,
            saturation: value,
            lightness: value,
        };
        assert!(edit.validate().is_ok() && BasicAdjustments::new(&edit).is_ok());
    }
    for value in [1.0001, -1.0001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for field in 0..3 {
            let mut edit = EditState::default();
            let band = &mut edit.color.hsl[2];
            match field {
                0 => band.hue = value,
                1 => band.saturation = value,
                _ => band.lightness = value,
            }
            assert!(edit.validate().is_err(), "{value} field {field}");
            assert!(BasicAdjustments::new(&edit).is_err());
        }
    }
    let mut edit = EditState::default();
    edit.color.hsl[1].lightness = 2.0;
    assert_eq!(
        edit.validate().unwrap_err().0,
        "color.hsl[1].lightness must be between -1 and +1"
    );
    // Everything color-related renders now; defringe and other effects do not.
    for mutate in [
        (|e: &mut EditState| e.color.scalars.defringe = 0.1) as fn(&mut EditState),
        |e| e.color.scalars.defringe = -0.1,
        |e| e.tone.clarity = 0.2,
    ] {
        let mut edit = EditState::default();
        mutate(&mut edit);
        edit.validate().unwrap();
        assert!(BasicAdjustments::new(&edit).is_err());
    }
}

#[test]
fn reset_hsl_clears_only_the_bands() {
    let mut edit = EditState::default();
    edit.color.hsl[4].hue = 0.3;
    edit.color.scalars.saturation = 0.2;
    edit.color.grading[1].chroma = 0.4;
    edit.reset_hsl();
    let mut expected = filter_core::edit::Color::default();
    expected.scalars.saturation = 0.2;
    expected.grading[1].chroma = 0.4;
    assert_eq!(edit.color, expected);
}

#[test]
fn grading_ranges_are_validated_with_inclusive_endpoints() {
    type Set = fn(&mut EditState, f32);
    let fields: [(&str, Set); 5] = [
        ("color.grading[1].hue", |e, v| e.color.grading[1].hue = v),
        ("color.grading[1].chroma", |e, v| {
            e.color.grading[1].chroma = v
        }),
        ("color.grading[2].lightness", |e, v| {
            e.color.grading[2].lightness = v
        }),
        ("color.grading[0].lightness", |e, v| {
            e.color.grading[0].lightness = v
        }),
        ("color.grading_balance", |e, v| {
            e.color.scalars.grading_balance = v
        }),
    ];
    for (name, set) in fields {
        let low = if name.ends_with("hue") || name.ends_with("chroma") {
            0.0
        } else {
            -1.0
        };
        for ok in [low, 1.0] {
            let mut edit = EditState::default();
            set(&mut edit, ok);
            assert!(edit.validate().is_ok(), "{name} {ok}");
        }
        for bad in [low - 0.001, 1.001, f32::NAN, f32::INFINITY] {
            let mut edit = EditState::default();
            set(&mut edit, bad);
            assert!(edit.validate().is_err(), "{name} {bad}");
            assert!(BasicAdjustments::new(&edit).is_err());
        }
    }
    let mut edit = EditState::default();
    edit.color.grading[1].chroma = 1.5;
    assert_eq!(
        edit.validate().unwrap_err().0,
        "color.grading[1].chroma must be between 0 and +1"
    );
}

#[test]
fn grading_flags_rows_and_only_chroma_or_lightness_activate_it() {
    let mut edit = EditState::default();
    edit.color.grading[0].hue = 0.5;
    edit.color.scalars.grading_balance = 0.5;
    let inert = BasicAdjustments::new(&edit).unwrap();
    assert_eq!(
        inert.uniform_rows(),
        BasicAdjustments::default().uniform_rows()
    );
    assert_eq!(inert.pixel([0.4, 0.3, 0.2, 1.0]), [0.4, 0.3, 0.2, 1.0]);

    edit.color.grading[2].chroma = 1.0;
    edit.color.grading[2].hue = 0.0;
    edit.color.grading[1].lightness = -1.0;
    let active = BasicAdjustments::new(&edit).unwrap();
    let rows = active.uniform_rows();
    let flags = [
        rows[5][2],
        rows[15][0],
        rows[15][1],
        rows[15][2],
        rows[15][3],
    ];
    assert_eq!(flags, [1.0, 0.0, 1.0, 1.0, 0.55 - 0.20 * 0.5]);
    close(
        [rows[14][0], rows[14][1], rows[13][2]],
        [0.10, 0.0, -0.09],
        1e-7,
    );
    assert_eq!(rows[12], [0.0; 4]);
}

#[test]
fn grading_tints_neutrals_and_runs_after_saturation_and_curves() {
    use filter_core::color::rec2020_to_oklab;
    let mut edit = EditState::default();
    edit.color.scalars.saturation = -1.0;
    edit.color.grading[2] = filter_core::edit::GradingWheel {
        hue: 0.12,
        chroma: 1.0,
        lightness: 0.0,
    };
    for curved in [false, true] {
        if curved {
            edit.curves.master.0 = vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]];
        }
        let out = BasicAdjustments::new(&edit)
            .unwrap()
            .pixel([0.9, 0.9, 0.9, 1.0]);
        let lab = rec2020_to_oklab([out[0], out[1], out[2]]);
        assert!(
            lab[1].hypot(lab[2]) > 0.05,
            "saturation -1 cannot undo it: {lab:?}"
        );
    }
}

#[test]
fn reset_grading_clears_wheels_and_balance_only() {
    let mut edit = EditState::default();
    edit.color.grading[1].chroma = 0.4;
    edit.color.scalars.grading_balance = 0.3;
    edit.color.hsl[4].hue = 0.3;
    edit.color.scalars.saturation = 0.2;
    edit.reset_grading();
    let mut expected = filter_core::edit::Color::default();
    expected.hsl[4].hue = 0.3;
    expected.scalars.saturation = 0.2;
    assert_eq!(edit.color, expected);
    edit.color.grading[0].lightness = 0.1;
    edit.reset_basic();
    assert_eq!(
        edit.color.grading[0].lightness, 0.1,
        "reset_basic keeps grading"
    );
}

fn mixed(f: impl FnOnce(&mut EditState)) -> BasicAdjustments {
    let mut edit = EditState::default();
    f(&mut edit);
    BasicAdjustments::new(&edit).unwrap()
}

#[test]
fn identity_mixer_keeps_neutral_and_white_balance_rows_bit_exact() {
    let default = BasicAdjustments::default();
    assert_eq!(
        mixed(|e| e.color.scalars.channel_mixer = IDENTITY).uniform_rows(),
        default.uniform_rows()
    );
    let reference = mixed(|e| e.calibration.temperature = 0.4);
    let again = mixed(|e| {
        e.calibration.temperature = 0.4;
        e.color.scalars.channel_mixer = IDENTITY;
    });
    assert_eq!(reference.uniform_rows(), again.uniform_rows());
    // A non-identity mixer or monochrome changes only rows 0-2.
    for adjustments in [
        mixed(|e| e.color.scalars.channel_mixer[0][1] = 0.25),
        mixed(|e| e.color.scalars.monochrome = true),
    ] {
        assert_ne!(adjustments.uniform_rows()[..3], default.uniform_rows()[..3]);
        assert_eq!(adjustments.uniform_rows()[3..], default.uniform_rows()[3..]);
    }
}

#[test]
fn mixer_is_folded_after_white_balance_in_linear_srgb_primaries() {
    let (mixer, temperature, tint) = (
        [[0.9, 0.2, -0.1], [0.0, 1.1, 0.1], [-0.2, 0.3, 0.9]],
        0.5,
        -0.3,
    );
    let adjustments = mixed(|e| {
        e.color.scalars.channel_mixer = mixer;
        e.calibration.temperature = temperature;
        e.calibration.tint = tint;
    });
    let rows = adjustments.uniform_rows();
    let folded = std::array::from_fn(|i| [rows[i][0], rows[i][1], rows[i][2]]);
    let wb = relative_white_balance(temperature, tint);
    for c in [[0.2, 0.5, 0.1], [1.0, 0.0, 0.0], [-0.1, 0.3, 2.0]] {
        // Reference: white balance in Rec.2020, then mix in linear sRGB.
        let balanced = transform(wb, c);
        let mixed = transform(mixer, rec2020_to_linear_srgb(balanced));
        let expected = linear_srgb_to_rec2020(mixed);
        close(transform(folded, c), expected, 2e-5);
    }
}

#[test]
fn monochrome_with_identity_mixer_is_exact_relative_luminance() {
    let rows = *mixed(|e| e.color.scalars.monochrome = true).uniform_rows();
    for row in &rows[..3] {
        close(
            [row[0], row[1], row[2]],
            [0.2627002, 0.67799807, 0.059301715],
            1e-6,
        );
        assert_eq!(rows[0], *row, "rows are identical");
    }
    let gray = mixed(|e| e.color.scalars.monochrome = true).pixel([0.4, 0.4, 0.4, 0.5]);
    close([gray[0], gray[1], gray[2]], [0.4; 3], 1e-6);
    assert_eq!(gray[3], 0.5);
}

#[test]
fn monochrome_output_channels_are_identical_and_gray_through_every_stage() {
    // Linear stages (exposure, white balance, mixer rows): bit-exact.
    let linear = mixed(|e| {
        e.color.scalars.monochrome = true;
        e.color.scalars.channel_mixer = [[0.3, 0.58, 0.12]; 3];
        e.calibration.exposure = 0.4;
        e.calibration.temperature = 0.3;
    });
    // Oklab and curve round trips add rounding noise, so R, G and B agree to a few
    // ulps rather than bit for bit.
    let perceptual = mixed(|e| {
        e.color.scalars.monochrome = true;
        e.color.scalars.channel_mixer = [[0.3, 0.58, 0.12]; 3];
        e.tone.contrast = 0.3;
        e.tone.shadows = 0.4;
        e.curves.master.0[1][1] = 0.9;
        e.color.scalars.saturation = 0.2;
        e.color.scalars.vibrance = 0.3;
        e.color.hsl[0].saturation = 0.5;
    });
    for p in [
        [0.9, 0.1, 0.2, 1.0],
        [-0.3, 0.2, 5.0, 0.5],
        [0.0, 0.0, 0.0, 0.0],
        [0.02, 0.3, 0.7, 1.0],
    ] {
        let out = linear.pixel(p);
        assert!(out[0] == out[1] && out[1] == out[2], "{p:?} -> {out:?}");
        assert_eq!(out[3], p[3]);
        let out = perceptual.pixel(p);
        close(
            [out[0], out[1], out[2]],
            [out[1]; 3],
            4e-6 * (1.0 + out[1].abs()),
        );
        assert_eq!(out[3], p[3]);
    }
    // Grading still tints a mono image.
    let toned = mixed(|e| {
        e.color.scalars.monochrome = true;
        e.color.grading[1].chroma = 0.5;
    })
    .pixel([0.3, 0.3, 0.3, 1.0]);
    assert!(toned[0] != toned[2]);
}

#[test]
fn mixer_with_unit_row_sums_preserves_neutrals() {
    let adjustments = mixed(|e| {
        e.color.scalars.channel_mixer = [[1.4, -0.3, -0.1], [-0.2, 1.5, -0.3], [0.1, -0.6, 1.5]];
    });
    for v in [0.0, 0.05, 0.4, 1.0, 3.0] {
        let out = adjustments.pixel([v, v, v, 1.0]);
        close([out[0], out[1], out[2]], [v; 3], 2e-5 * (1.0 + v));
    }
    let tinted = adjustments.pixel([0.6, 0.2, 0.1, 1.0]);
    assert!((tinted[0] - 0.6).abs() > 0.01, "colors do change");
}

#[test]
fn mixer_ranges_are_validated_with_inclusive_endpoints() {
    for value in [-2.0, 0.0, 2.0] {
        let mut edit = EditState::default();
        edit.color.scalars.channel_mixer[2][0] = value;
        edit.validate().unwrap();
        BasicAdjustments::new(&edit).unwrap();
    }
    for value in [2.0001, -2.0001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut edit = EditState::default();
        edit.color.scalars.channel_mixer[1][2] = value;
        assert!(edit.validate().is_err(), "{value}");
        assert!(BasicAdjustments::new(&edit).is_err());
    }
    let mut edit = EditState::default();
    edit.color.scalars.channel_mixer[1][2] = 3.0;
    assert_eq!(
        edit.validate().unwrap_err().0,
        "color.channel_mixer[1][2] must be between -2 and +2"
    );
    let mut edit = EditState::default();
    edit.color.scalars.defringe = f32::NAN;
    assert!(edit.validate().is_err());
}

#[test]
fn reset_mixer_and_bw_response_touch_only_the_mixer() {
    let mut edit = EditState::default();
    edit.color.scalars.vibrance = 0.2;
    edit.color.hsl[2].hue = 0.3;
    edit.color.grading[0].chroma = 0.4;
    let others = edit.color.clone();
    edit.apply_bw_response([0.4, 0.55, 0.05]);
    let mut expected = others.clone();
    expected.scalars.monochrome = true;
    expected.scalars.channel_mixer = [[0.4, 0.55, 0.05]; 3];
    assert_eq!(edit.color, expected);
    edit.validate().unwrap();
    // Unchecking monochrome alone leaves equal rows, hence a gray image.
    edit.color.scalars.monochrome = false;
    // Equal mixer rows without monochrome give gray to rounding (not bit-exact).
    let gray = BasicAdjustments::new(&edit)
        .unwrap()
        .pixel([0.8, 0.1, 0.1, 1.0]);
    close([gray[0], gray[1], gray[2]], [gray[0]; 3], 1e-6);
    edit.reset_mixer();
    assert_eq!(edit.color, others);
    edit.color.scalars.monochrome = true;
    edit.reset_basic();
    assert!(edit.color.scalars.monochrome, "reset_basic keeps mono");
}
