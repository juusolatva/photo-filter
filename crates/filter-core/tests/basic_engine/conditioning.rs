//! Numerical conditioning of the HSL stage against GPU cube-root error.
use super::*;

/// The GPU cube root is Newton-refined to within about an ulp, but the HSL hue
/// weights and chroma gate are steep. A relative 1.2e-7 error in each Oklab cube
/// root (one ulp for roots in [0.5, 1), in every sign combination) must move the
/// output by less than the GPU parity tolerance. Extreme opposed adjacent-band
/// settings measured about 1.9x the tolerance at 3e-7 (about 2.5 ulp), so parity
/// relies on the refined root.
#[test]
fn hsl_output_is_well_conditioned_against_cube_root_error() {
    let edits = conditioning_edits();
    let inputs = conditioning_inputs();
    let rel = 1.2e-7f32;
    let mut worst = Conditioning::default();
    for edit in &edits {
        let adjustments = BasicAdjustments::new(edit).unwrap();
        for rgb in &inputs {
            worst.merge(perturbation_ratio(&adjustments, *rgb, rel));
        }
    }
    let (ratio, at) = (worst.ratio, worst.at);
    println!("max cube-root conditioning ratio: {ratio} at {at}");
    assert!(ratio < 1.0, "ratio {ratio} at {at}");
}

#[derive(Default)]
struct Conditioning {
    ratio: f32,
    at: String,
}
impl Conditioning {
    fn merge(&mut self, other: Self) {
        if other.ratio > self.ratio {
            *self = other;
        }
    }
}

/// Extreme single-band edits plus seeded random all-band edits.
fn conditioning_edits() -> Vec<EditState> {
    use filter_core::edit::HslBand;
    let mut seed = 7919u32;
    let mut lcg = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1 << 23) as f32 - 1.0
    };
    let mut edits = Vec::new();
    for band in 0..8 {
        let mut e = EditState::default();
        e.color.hsl[band] = HslBand {
            hue: 0.9,
            saturation: [0.6, -1.0][band % 2],
            lightness: [-0.7, 1.0, 1.0][band % 3],
        };
        edits.push(e);
    }
    for _ in 0..3 {
        let mut e = EditState::default();
        for band in &mut e.color.hsl {
            *band = HslBand {
                hue: lcg(),
                saturation: lcg(),
                lightness: lcg(),
            };
        }
        e.color.scalars.vibrance = 0.5;
        e.color.scalars.saturation = -0.3;
        e.tone.contrast = 0.5;
        edits.push(e);
    }
    edits
}

/// Hue sweeps across the chroma gate, plus gray, black, negative and HDR pixels.
fn conditioning_inputs() -> Vec<[f32; 3]> {
    let lab = |degrees: f32, chroma: f32, l: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        oklab_to_rec2020([l, chroma * cos, chroma * sin])
    };
    let mut inputs = Vec::new();
    for i in 0..400 {
        let x = i as f32 / 400.0;
        inputs.push(lab(x * 360.0, 0.02 + 0.2 * x, 0.6));
        inputs.push(lab(
            x * 360.0 + 3.0,
            [0.003, 0.006, 0.02, 0.045, 0.2][i % 5],
            0.2 + 0.6 * x,
        ));
    }
    inputs.extend([[0.18; 3], [0.0; 3], [-0.3, 0.2, 0.05], [4.0, 0.1, -0.2]]);
    inputs
}

/// Largest output shift over every sign combination of the cube-root error,
/// relative to the GPU parity tolerance.
fn perturbation_ratio(adjustments: &BasicAdjustments, rgb: [f32; 3], rel: f32) -> Conditioning {
    let px = [rgb[0], rgb[1], rgb[2], 1.0];
    let base = adjustments.pixel(px);
    let mut worst = Conditioning::default();
    for signs in 0..8u32 {
        let err = std::array::from_fn(|i| if signs >> i & 1 == 0 { rel } else { -rel });
        let out = adjustments.pixel_perturbed(px, err);
        for c in 0..3 {
            let ratio = (out[c] - base[c]).abs() / (2e-5 * (1.0 + base[c].abs()));
            worst.merge(Conditioning {
                ratio,
                at: format!("{rgb:?} channel {c}: {} -> {}", base[c], out[c]),
            });
        }
    }
    worst
}
