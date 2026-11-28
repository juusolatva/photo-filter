use super::*;

#[test]
fn slider_text_round_trips_and_clamps() {
    let amount = &SPECS[0];
    assert_eq!((amount.format)(-0.35), "-35");
    assert_eq!((amount.parse)("-35"), Some(-0.35));
    assert_eq!((amount.parse)("-250"), Some(-1.0));
    let midpoint = &SPECS[1];
    assert_eq!((midpoint.format)(0.5), "50");
    assert_eq!((midpoint.parse)("150 %"), Some(1.0));
    assert_eq!((midpoint.parse)("nan"), None);
}

#[test]
fn specs_cover_each_control_within_validated_ranges() {
    let mut finishing = Finishing::default();
    for (i, spec) in SPECS.iter().enumerate() {
        *(spec.slot)(&mut finishing) = spec.range.1;
        assert_eq!(finishing.vignette()[i], spec.range.1, "{}", spec.label);
        *(spec.slot)(&mut finishing) = spec.range.0;
    }
    let mut edit = filter_core::edit::EditState::default();
    for spec in &SPECS {
        for bound in [spec.range.0, spec.range.1] {
            *(spec.slot)(&mut edit.finishing) = bound;
            edit.validate().unwrap();
        }
        *(spec.slot)(&mut edit.finishing) = spec.range.1 + 0.01;
        assert!(edit.validate().is_err(), "{}", spec.label);
        edit.finishing.reset_vignette();
    }
}

#[test]
fn reset_keeps_the_lut_and_grain() {
    let mut finishing = Finishing {
        vignette_amount: -0.5,
        vignette_midpoint: 0.2,
        vignette_roundness: 1.0,
        vignette_feather: 0.0,
        grain_amount: 0.3,
        lut_strength: 0.4,
        ..Default::default()
    };
    finishing.reset_vignette();
    assert_eq!(finishing.vignette(), Finishing::default().vignette());
    assert_eq!((finishing.grain_amount, finishing.lut_strength), (0.3, 0.4));
}
