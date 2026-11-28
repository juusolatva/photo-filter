mod common;
use common::*;
use filter_core::{
    buffer::ImageBuffer,
    color::{linear_srgb_to_rec2020, linear_to_srgb, rec2020_to_linear_srgb, srgb_to_linear},
    cpu_eval::{BasicAdjustments, pixel_uv},
    edit::EditState,
    histogram::Histogram,
    preset::{Preset, PresetPatch, Sections},
};
use half::f16;
use serde_json::json;

const PIXEL: [f32; 4] = [0.2, 0.5, 0.8, 0.5];
const SQUARE: [f32; 2] = [100.0, 100.0];
const WIDE: [f32; 2] = [200.0, 100.0];

fn vignette_edit(amount: f32, midpoint: f32, roundness: f32, feather: f32) -> EditState {
    let mut edit = EditState::default();
    edit.finishing.vignette_amount = amount;
    edit.finishing.vignette_midpoint = midpoint;
    edit.finishing.vignette_roundness = roundness;
    edit.finishing.vignette_feather = feather;
    edit
}
fn engine(edit: &EditState) -> BasicAdjustments {
    BasicAdjustments::new(edit).unwrap()
}
/// Gain recovered from the grey pixel `[1, 1, 1]`, which only the vignette scales.
fn gain(e: &BasicAdjustments, uv: [f32; 2], frame: [f32; 2]) -> f32 {
    e.pixel_at([1.0, 1.0, 1.0, 1.0], uv, frame)[0]
}
fn near(a: f32, b: f32, tolerance: f32) {
    assert!((a - b).abs() <= tolerance, "{a} vs {b}");
}

#[test]
fn inactive_vignette_is_bit_identical_to_default() {
    let plain = engine(&EditState::default());
    let mut off = vignette_edit(0.0, 0.2, -0.7, 1.0);
    off.calibration.exposure = 0.0;
    let off = engine(&off);
    assert!(off.vignette().is_none());
    assert!(off.is_neutral());
    assert_eq!(off.finish_rows(), [[0.0; 4]; 5]);
    assert_eq!(off.uniform_rows(), plain.uniform_rows());
    let samples = [
        [0.2, 0.5, 0.8, 0.5],
        [-0.1, 0.0, 3.0, 1.0],
        [f32::NAN, 0.0, 0.0, 1.0],
        [f32::INFINITY, 0.2, f32::NEG_INFINITY, 1.0],
    ];
    for uv in [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0], [0.9, 0.1]] {
        for p in samples {
            let a = off.pixel_at(p, uv, WIDE).map(f32::to_bits);
            let b = plain.pixel_at(p, uv, WIDE).map(f32::to_bits);
            assert_eq!(a, b);
        }
    }
}

#[test]
fn active_vignette_is_not_neutral_but_keeps_uniform_rows() {
    let plain = engine(&EditState::default());
    let on = engine(&vignette_edit(-0.5, 0.5, 0.0, 0.5));
    assert!(on.vignette().is_some());
    assert!(plain.is_neutral());
    assert!(!on.is_neutral());
    assert_eq!(on.uniform_rows(), plain.uniform_rows());
    let v = on.vignette().unwrap();
    assert_eq!(
        (v.amount, v.midpoint, v.roundness, v.feather),
        (-0.5, 0.5, 0.0, 0.5)
    );
    assert_eq!(v.crop, [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn finish_rows_layout() {
    let rows = engine(&vignette_edit(-0.4, 0.5, 0.25, 0.5)).finish_rows();
    assert_eq!(rows[0], [0.0; 4]);
    assert_eq!(rows[1], [0.0; 4]);
    assert_eq!(rows[2], [0.0; 4]);
    // lo = 0.5 * 0.5, hi = 0.5 + 0.5 * 0.5, so 1 / (hi - lo) = 2.
    assert_eq!(rows[3], [-0.4, 0.25, 2.0, 0.25]);
    assert_eq!(rows[4], [0.5, 0.5, 2.0, 2.0]);
    // Zero feather widens to the minimum ramp: lo = 0.3, hi = 0.31.
    let narrow = engine(&vignette_edit(0.3, 0.3, 0.0, 0.0)).finish_rows();
    near(narrow[3][1], 0.3, 1e-6);
    near(narrow[3][2], 100.0, 1e-3);
    // Midpoint 1 collapses the ramp to [1, 1.01].
    let edge = engine(&vignette_edit(0.3, 1.0, 0.0, 0.0)).finish_rows();
    near(edge[3][1], 1.0, 1e-6);
    near(edge[3][2], 100.0, 1e-3);
    // A LUT fills rows 0-2 independently of the vignette rows.
    let mut both = with_lut(invert(), 0.5);
    both.finishing.vignette_amount = 0.2;
    let rows = engine(&both).finish_rows();
    assert_eq!(rows[0][3], 0.5);
    assert_eq!(rows[1][3], 1.0);
    assert_eq!(rows[2][3], 1.0);
    assert_eq!(rows[3][0], 0.2);
    let lut_only = engine(&with_lut(invert(), 0.5)).finish_rows();
    assert_eq!(rows[..3], lut_only[..3]);
    assert_eq!(lut_only[3], [0.0; 4]);
    assert_eq!(lut_only[4], [0.0; 4]);
}

#[test]
fn gain_is_one_at_centre_and_one_plus_amount_at_corners() {
    for amount in [-1.0, -0.4, 0.6, 1.0] {
        // feather 0.5, midpoint 0.5: ramp [0.25, 0.75], so corners (r = 1) saturate.
        let e = engine(&vignette_edit(amount, 0.5, 0.0, 0.5));
        for frame in [SQUARE, WIDE, [37.0, 211.0]] {
            near(gain(&e, [0.5, 0.5], frame), 1.0, 1e-6);
            for uv in [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
                near(gain(&e, uv, frame), 1.0 + amount, 1e-6);
            }
        }
        assert_eq!(
            e.vignette_gain([1.0, 1.0], WIDE),
            gain(&e, [1.0, 1.0], WIDE)
        );
    }
}

#[test]
fn symmetric_about_the_centre() {
    for roundness in [-1.0, -0.3, 0.0, 0.6, 1.0] {
        let e = engine(&vignette_edit(-0.7, 0.4, roundness, 0.6));
        let frame = [64.0, 24.0];
        for (x, y) in [(3, 2), (10, 5), (31, 11), (0, 0), (20, 7)] {
            let g = e.vignette_gain(pixel_uv(x, y, frame), frame);
            for (mx, my) in [(63 - x, y), (x, 23 - y), (63 - x, 23 - y)] {
                let m = e.vignette_gain(pixel_uv(mx, my, frame), frame);
                near(g, m, 1e-6);
            }
        }
    }
}

#[test]
fn darkening_is_monotonic_along_a_diagonal() {
    for roundness in [-1.0, 0.0, 1.0] {
        let e = engine(&vignette_edit(-0.8, 0.3, roundness, 0.4));
        let frame = [300.0, 200.0];
        let mut last = f32::INFINITY;
        let mut dipped = false;
        for i in 0..=100 {
            let s = i as f32 / 100.0;
            let g = e.vignette_gain([0.5 + 0.5 * s, 0.5 + 0.5 * s], frame);
            assert!(
                g <= last + 1e-6,
                "roundness {roundness}: {g} > {last} at {s}"
            );
            dipped |= g < 0.999;
            last = g;
        }
        assert!(dipped);
        near(last, 0.2, 1e-6);
    }
    // Brightening is the mirror image.
    let e = engine(&vignette_edit(0.8, 0.3, 0.0, 0.4));
    let mut last = 0.0;
    for i in 0..=100 {
        let s = i as f32 / 100.0;
        let g = e.vignette_gain([0.5 + 0.5 * s, 0.5], WIDE);
        assert!(g >= last - 1e-6);
        last = g;
    }
}

#[test]
fn roundness_circle_is_equidistant_in_pixels() {
    let e = engine(&vignette_edit(-0.8, 0.5, 1.0, 0.5));
    // 40 pixels from the centre of a 200x100 frame, along each axis.
    let horizontal = gain(&e, [0.5 + 40.0 / 200.0, 0.5], WIDE);
    let vertical = gain(&e, [0.5, 0.5 + 40.0 / 100.0], WIDE);
    assert!(horizontal < 1.0 && horizontal > 0.2);
    near(horizontal, vertical, 1e-6);
    // The circle still reaches radius 1 at the corners.
    near(gain(&e, [1.0, 1.0], WIDE), 0.2, 1e-6);
    // The default ellipse does not treat them alike: it follows the frame.
    let ellipse = engine(&vignette_edit(-0.8, 0.5, 0.0, 0.5));
    let h = gain(&ellipse, [0.5 + 40.0 / 200.0, 0.5], WIDE);
    let v = gain(&ellipse, [0.5, 0.5 + 40.0 / 100.0], WIDE);
    assert!(v < h - 0.01, "{h} {v}");
}

#[test]
fn roundness_square_reaches_edge_midpoints_with_corner_gain() {
    // Ramp ends at 0.6 < 1, and the ellipse only reaches 0.707 at an edge midpoint
    // of the default shape, so use a late ramp to separate the shapes.
    let square = engine(&vignette_edit(-0.5, 0.5, -1.0, 0.2));
    for uv in [[1.0, 0.5], [0.0, 0.5], [0.5, 0.0], [0.5, 1.0]] {
        near(
            gain(&square, uv, WIDE),
            gain(&square, [1.0, 1.0], WIDE),
            1e-6,
        );
        near(gain(&square, uv, WIDE), 0.5, 1e-6);
    }
    let late = vignette_edit(-0.5, 0.9, 0.0, 0.0);
    let ellipse = engine(&late);
    near(gain(&ellipse, [1.0, 0.5], WIDE), 1.0, 1e-6);
    near(gain(&ellipse, [1.0, 1.0], WIDE), 0.5, 1e-6);
    let mut late_square = late;
    late_square.finishing.vignette_roundness = -1.0;
    let late_square = engine(&late_square);
    near(gain(&late_square, [1.0, 0.5], WIDE), 0.5, 1e-6);
}

#[test]
fn roundness_zero_follows_the_frame_aspect() {
    let e = engine(&vignette_edit(-0.8, 0.5, 0.0, 0.5));
    // Same normalized offsets give the same gain in any frame shape.
    for frame in [SQUARE, WIDE, [30.0, 300.0]] {
        near(
            gain(&e, [0.7, 0.5], frame),
            gain(&e, [0.5, 0.7], frame),
            1e-6,
        );
        near(
            gain(&e, [0.7, 0.5], frame),
            gain(&e, [0.7, 0.5], SQUARE),
            1e-6,
        );
    }
    // The ellipse scales with the offset on both axes at once.
    let diagonal = gain(&e, [0.7, 0.7], WIDE);
    assert!(diagonal < gain(&e, [0.7, 0.5], WIDE));
}

#[test]
fn amount_sign_darkens_or_brightens() {
    let dark = engine(&vignette_edit(-0.5, 0.5, 0.0, 0.5));
    let light = engine(&vignette_edit(0.5, 0.5, 0.0, 0.5));
    let corner = [1.0, 1.0];
    let base = engine(&EditState::default()).pixel_at(PIXEL, corner, WIDE);
    let d = dark.pixel_at(PIXEL, corner, WIDE);
    let l = light.pixel_at(PIXEL, corner, WIDE);
    for c in 0..3 {
        near(d[c], base[c] * 0.5, 1e-6);
        near(l[c], base[c] * 1.5, 1e-6);
    }
    // A pure gain keeps hue: channel ratios are unchanged.
    near(d[0] / d[2], base[0] / base[2], 1e-5);
}

#[test]
fn alpha_is_unchanged() {
    let e = engine(&vignette_edit(-1.0, 0.0, 0.0, 0.0));
    for a in [0.0, 0.25, 0.5, 1.0] {
        let out = e.pixel_at([0.3, 0.4, 0.5, a], [1.0, 1.0], WIDE);
        assert_eq!(out[3], a);
        assert!(out[0] < 0.3);
    }
}

#[test]
fn nonfinite_rgb_passes_through() {
    let e = engine(&vignette_edit(-1.0, 0.0, 0.0, 0.0));
    let plain = engine(&EditState::default());
    for p in [
        [f32::NAN, 0.2, 0.2, 1.0],
        [0.2, f32::INFINITY, 0.2, 0.5],
        [0.2, 0.2, f32::NEG_INFINITY, 1.0],
    ] {
        let a = e.pixel_at(p, [1.0, 1.0], WIDE).map(f32::to_bits);
        let b = plain.pixel_at(p, [1.0, 1.0], WIDE).map(f32::to_bits);
        assert_eq!(a, b);
    }
}

#[test]
fn vignette_applies_to_the_lut_output() {
    let mut edit = with_lut(invert(), 1.0);
    edit.finishing.vignette_amount = -0.5;
    edit.finishing.vignette_midpoint = 0.5;
    edit.finishing.vignette_feather = 0.5;
    let both = engine(&edit);
    let lut_only = engine(&with_lut(invert(), 1.0));
    let encoded = [0.2, 0.5, 0.8].map(srgb_to_linear);
    let rgb = linear_srgb_to_rec2020(encoded);
    let p = [rgb[0], rgb[1], rgb[2], 0.5];
    let reference = lut_only.pixel_at(p, [1.0, 1.0], WIDE);
    let out = both.pixel_at(p, [1.0, 1.0], WIDE);
    for c in 0..3 {
        near(out[c], reference[c] * 0.5, 1e-6);
    }
    // Vignetting the input instead would give a different color: the LUT is
    // nonlinear, so the gain does not commute with it.
    let swapped = lut_only.pixel_at([p[0] * 0.5, p[1] * 0.5, p[2] * 0.5, p[3]], [1.0, 1.0], WIDE);
    assert!((0..3).any(|c| (swapped[c] - out[c]).abs() > 1e-3));
    // And the LUT output decodes to the inverted encoding before the gain.
    let lut_encoded =
        rec2020_to_linear_srgb([reference[0], reference[1], reference[2]]).map(linear_to_srgb);
    for (v, e) in lut_encoded.iter().zip([0.2f32, 0.5, 0.8]) {
        near(*v, 1.0 - e, 2e-5);
    }
    // At the centre the stack equals the LUT alone.
    let centre = both.pixel_at(p, [0.5, 0.5], WIDE);
    for c in 0..4 {
        near(centre[c], reference[c], 1e-5);
    }
}

#[test]
fn zero_feather_stays_continuous() {
    let e = engine(&vignette_edit(-1.0, 0.5, 0.0, 0.0));
    let frame = [1000.0, 1000.0];
    let mut worst = 0.0f32;
    let mut last = e.vignette_gain(pixel_uv(500, 500, frame), frame);
    for x in 501..1000 {
        let g = e.vignette_gain(pixel_uv(x, 500, frame), frame);
        worst = worst.max((g - last).abs());
        last = g;
    }
    // Minimum ramp 0.01 over a per-pixel radius step of 0.002 / sqrt(2): the
    // steepest smoothstep slope 1.5 allows at most ~0.22, never a full step of 1.
    assert!(worst > 0.01, "the edge exists: {worst}");
    assert!(worst < 0.25, "no jump: {worst}");
    near(last, 0.0, 1e-6);
}

#[test]
fn apply_matches_pixel_at_per_pixel() {
    let (w, h) = (7usize, 5usize);
    let mut edit = vignette_edit(-0.6, 0.3, 0.4, 0.7);
    edit.calibration.exposure = 0.4;
    edit.color.scalars.saturation = 0.2;
    let e = engine(&edit);
    let source: Vec<[f32; 4]> = (0..w * h)
        .map(|i| {
            let t = i as f32 / (w * h) as f32;
            [t, 1.0 - t, 0.5 * t + 0.1, 0.25 + 0.5 * t]
        })
        .collect();
    let mut pixels = source.clone();
    e.apply(&mut pixels, w);
    let frame = [w as f32, h as f32];
    for (i, (out, src)) in pixels.iter().zip(&source).enumerate() {
        let uv = pixel_uv((i % w) as u32, (i / w) as u32, frame);
        let expected = e.pixel_at(*src, uv, frame);
        assert_eq!(out.map(f32::to_bits), expected.map(f32::to_bits));
    }
    let last = w * h - 1;
    assert!(pixels[last][0] < e.pixel_at(source[last], [0.5, 0.5], frame)[0]);
}

#[test]
fn validation_endpoints_are_inclusive() {
    type Set = fn(&mut EditState, f32);
    let fields: [(&str, Set, f32, f32); 4] = [
        ("amount", |e, v| e.finishing.vignette_amount = v, -1.0, 1.0),
        (
            "midpoint",
            |e, v| e.finishing.vignette_midpoint = v,
            0.0,
            1.0,
        ),
        (
            "roundness",
            |e, v| e.finishing.vignette_roundness = v,
            -1.0,
            1.0,
        ),
        ("feather", |e, v| e.finishing.vignette_feather = v, 0.0, 1.0),
    ];
    for (name, set, lo, hi) in fields {
        for ok in [lo, hi] {
            let mut edit = EditState::default();
            set(&mut edit, ok);
            edit.validate()
                .unwrap_or_else(|e| panic!("{name} {ok}: {e}"));
            BasicAdjustments::new(&edit).unwrap_or_else(|e| panic!("{name} {ok}: {e}"));
        }
        for bad in [
            lo - 0.001,
            hi + 0.001,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            let mut edit = EditState::default();
            set(&mut edit, bad);
            assert!(edit.validate().is_err(), "{name} {bad}");
            assert!(BasicAdjustments::new(&edit).is_err(), "{name} {bad}");
        }
    }
}

#[test]
fn vignette_fields_round_trip_through_presets() {
    let mut edit = vignette_edit(-0.35, 0.6, -0.2, 0.15);
    edit.calibration.exposure = 0.5;
    let preset = Preset::capture("Vignette", &edit, &Sections::ALL).unwrap();
    let json = preset.to_json().unwrap();
    let back = Preset::from_json(&json).unwrap();
    assert_eq!(back, preset);
    let mut target = EditState::default();
    back.apply_to(&mut target, &Sections::ALL).unwrap();
    assert_eq!(target.finishing.vignette(), [-0.35, 0.6, -0.2, 0.15]);
    assert_eq!(target, edit);
    // Without the Finishing section the vignette stays out of the patch.
    let mut other = EditState::default();
    let mut sections = Sections::ALL;
    sections.finishing = false;
    back.apply_to(&mut other, &sections).unwrap();
    assert_eq!(other.finishing.vignette(), [0.0, 0.5, 0.0, 0.5]);
    // Out-of-range values in a file are rejected.
    let mut raw: serde_json::Value = serde_json::from_str(&json).unwrap();
    raw["patch"]["finishing"]["vignette_feather"] = json!(1.5);
    assert!(Preset::from_json(&raw.to_string()).is_err());
}

#[test]
fn vignette_only_patch_leaves_the_lut_untouched() {
    let patch: PresetPatch = serde_json::from_value(json!({
        "finishing": {"vignette_amount": -0.5, "vignette_feather": 0.25}
    }))
    .unwrap();
    let mut edit = with_lut(invert(), 0.7);
    edit.finishing.vignette_midpoint = 0.8;
    let before = edit.clone();
    edit.apply(&patch, &Sections::ALL).unwrap();
    assert_eq!(edit.finishing.lut, before.finishing.lut);
    assert_eq!(edit.finishing.lut_strength, 0.7);
    // Fields absent from the patch keep their values.
    assert_eq!(edit.finishing.vignette(), [-0.5, 0.8, 0.0, 0.25]);
    edit.finishing.reset_vignette();
    assert_eq!(edit.finishing.vignette(), [0.0, 0.5, 0.0, 0.5]);
    assert_eq!(edit.finishing.lut, before.finishing.lut);
    assert_eq!(edit.finishing.lut_strength, 0.7);
}

fn grey_image(width: u32, height: u32) -> ImageBuffer {
    let half = f16::from_f32(0.5);
    let pixels = vec![[half, half, half, f16::ONE]; (width * height) as usize];
    ImageBuffer::new(width, height, pixels).unwrap()
}

#[test]
fn histogram_framed_reference_sees_the_source_frame() {
    let image = grey_image(16, 16);
    let e = engine(&vignette_edit(-0.9, 0.3, 1.0, 0.3));
    let own = Histogram::reference_preview(&image, &e).unwrap();
    assert_eq!(
        Histogram::reference_preview_framed(&image, &e, [16.0, 16.0]).unwrap(),
        own
    );
    // A square proxy of a wide source: the circle follows the source aspect, so
    // the distribution changes.
    let wide = Histogram::reference_preview_framed(&image, &e, [64.0, 16.0]).unwrap();
    assert_ne!(wide.bins, own.bins);
    assert_eq!(wide.sampled, own.sampled);
    // The vignette itself darkens the image compared with no vignette at all.
    let plain = engine(&EditState::default());
    let flat = Histogram::reference_preview(&image, &plain).unwrap();
    assert_ne!(own.bins, flat.bins);
    // At roundness 0 the aspect does not matter, only the normalized position.
    let ellipse = engine(&vignette_edit(-0.9, 0.3, 0.0, 0.3));
    assert_eq!(
        Histogram::reference_preview_framed(&image, &ellipse, [64.0, 16.0]).unwrap(),
        Histogram::reference_preview(&image, &ellipse).unwrap()
    );
}
