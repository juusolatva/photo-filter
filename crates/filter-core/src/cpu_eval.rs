//! CPU reference for the basic pointwise WGSL stages, in straight linear Rec.2020:
//! calibration (with the folded channel mixer or monochrome), tone, tone curves, then
//! the HSL mixer, vibrance/saturation and color grading, then the Finishing `.cube`
//! LUT and vignette. The Finishing stages wrap the rest (`pixel_at` over
//! `adjust_perturbed`) so the early returns of the adjustment stages stay intact;
//! their parameters are the separate `finish_rows`, which keeps `BasicRows` at 256
//! bytes. The vignette is the only stage that depends on pixel position, so it
//! needs `pixel_at`; `pixel` is for edits without one. Spatial filters and
//! custom-stack execution are separate work.
use crate::{
    color::{
        linear_srgb_to_rec2020, linear_to_srgb, oklab_to_rec2020, rec2020_to_linear_srgb,
        rec2020_to_oklab_perturbed, relative_white_balance, srgb_to_linear, transform,
    },
    curve::CurveLut,
    edit::{EditState, Finishing, ModelError},
    grading::{self, GRADE_ROWS, HSL_ROWS},
    lut::{CubeLut, any_nonfinite3},
    preset::Sections,
};
use rayon::prelude::*;
use std::sync::Arc;

/// Vec4 rows in the `BasicParams` uniform.
pub const BASIC_ROWS: usize = 16;
/// The `BasicParams` uniform: 16 vec4 rows, 256 bytes. See `working.wgsl`.
pub type BasicRows = [[f32; 4]; BASIC_ROWS];
/// First row of the HSL uniform data (hue, saturation, lightness).
const HSL_START: usize = 6;
/// First row of the grading data: shadows, midtones, highlights.
const GRADE_START: usize = 12;
/// Row holding the stage flags: x HSL active, y grading active, z any color stage
/// active, w grading pivot.
const FLAGS: usize = 15;

/// Vec4 rows in the `FinishParams` uniform (80 bytes).
pub const FINISH_ROWS: usize = 5;
/// `FinishParams`, see `vignette.wgsl`. Rows 0-2 are the LUT: row 0 domain min xyz
/// and strength, row 1 domain max xyz and the active flag (0 or 1), row 2
/// `1 / (max - min)` xyz and `N - 1`; all zero without an active LUT. Rows 3-4 are
/// the vignette: row 3 amount, ramp start, `1 / ramp width` and roundness, row 4
/// the crop centre xy and `1 / half extent` xy; all zero when the amount is zero.
pub type FinishRows = [[f32; 4]; FINISH_ROWS];
/// Narrowest vignette ramp, in normalized radius. Keeps the falloff continuous at
/// zero feather, so CPU and GPU never differ by a whole step at the edge.
pub const VIGNETTE_MIN_RAMP: f32 = 0.01;

/// The active LUT stage: a LUT is present and its strength is above zero.
#[derive(Clone, Debug)]
pub struct LutStage {
    pub lut: Arc<CubeLut>,
    pub strength: f32,
}

/// The active vignette: a nonzero amount. Fields are the validated edit values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VignetteStage {
    pub amount: f32,
    pub midpoint: f32,
    pub roundness: f32,
    pub feather: f32,
    /// Normalized crop [left, top, right, bottom] the vignette is relative to.
    pub crop: [f32; 4],
}

/// Validated immutable snapshot, shared by CPU probes, preview and tiled export.
#[derive(Clone, Debug)]
pub struct BasicAdjustments {
    pub(crate) rows: BasicRows,
    /// Baked tone curves; `None` when all are the identity.
    curves: Option<Arc<CurveLut>>,
    /// Finishing LUT; `None` without a LUT or at strength 0.
    lut: Option<LutStage>,
    /// Finishing vignette; `None` at amount 0.
    vignette: Option<VignetteStage>,
    /// `FinishParams` rows, derived once from `lut` and `vignette`.
    finish: FinishRows,
}
impl Default for BasicAdjustments {
    fn default() -> Self {
        Self::new(&EditState::default()).expect("neutral edit")
    }
}
/// The `BasicParams` rows of a validated `edit`: white balance folded with
/// the channel mixer, exposure and tone, color, HSL, grading and stage flags.
fn basic_rows(edit: &EditState, curves_active: bool) -> BasicRows {
    let c = &edit.calibration;
    let t = &edit.tone;
    let color = &edit.color.scalars;
    let wb = relative_white_balance(c.temperature, c.tint);
    // Identity mixer with monochrome off keeps the white-balance rows untouched.
    let wb = grading::fold_mixer(&wb, &color.channel_mixer, color.monochrome).unwrap_or(wb);
    let tone_active = [
        t.brightness,
        t.contrast,
        t.highlights,
        t.shadows,
        t.whites,
        t.blacks,
    ]
    .iter()
    .any(|v| *v != 0.0);
    let hsl_active = grading::hsl_active(&edit.color.hsl);
    let grading_active = grading::grading_active(&edit.color.grading);
    let color_active =
        color.vibrance != 0.0 || color.saturation != 0.0 || hsl_active || grading_active;
    let flag = |on: bool| if on { 1.0 } else { 0.0 };
    let mut rows = [[0.0; 4]; BASIC_ROWS];
    rows[..6].copy_from_slice(&[
        [wb[0][0], wb[0][1], wb[0][2], 0.0],
        [wb[1][0], wb[1][1], wb[1][2], 0.0],
        [wb[2][0], wb[2][1], wb[2][2], 0.0],
        [c.exposure.exp2(), t.brightness, t.contrast, t.highlights],
        [t.shadows, t.whites, t.blacks, flag(curves_active)],
        [
            color.vibrance,
            color.saturation,
            flag(tone_active || color_active),
            flag(tone_active),
        ],
    ]);
    rows[HSL_START..HSL_START + HSL_ROWS].copy_from_slice(&grading::hsl_rows(&edit.color.hsl));
    rows[GRADE_START..GRADE_START + GRADE_ROWS]
        .copy_from_slice(&grading::grade_rows(&edit.color.grading));
    rows[FLAGS] = [
        flag(hsl_active),
        flag(grading_active),
        flag(color_active),
        // Only read when grading is active; zero keeps neutral rows all-zero.
        if grading_active {
            grading::grade_pivot(color.grading_balance)
        } else {
            0.0
        },
    ];
    rows
}

/// The LUT stage, active while a LUT is loaded at a positive strength.
fn lut_stage(finishing: &Finishing) -> Option<LutStage> {
    finishing
        .lut
        .cube()
        .filter(|_| finishing.lut_strength > 0.0)
        .map(|lut| LutStage {
            lut: Arc::clone(lut),
            strength: finishing.lut_strength,
        })
}

/// The vignette stage, active at a nonzero amount.
fn vignette_stage(edit: &EditState) -> Option<VignetteStage> {
    let f = &edit.finishing;
    (f.vignette_amount != 0.0).then_some(VignetteStage {
        amount: f.vignette_amount,
        midpoint: f.vignette_midpoint,
        roundness: f.vignette_roundness,
        feather: f.vignette_feather,
        crop: edit.crop.0,
    })
}

impl BasicAdjustments {
    /// Edit sections holding active effects this renderer does not implement yet
    /// (clarity, defringe, detail, grain, enabled custom-stack nodes). Parameters
    /// of an inactive effect (sharpening radius at amount 0, grain size at amount 0)
    /// are inert. Calibration and curves always render. Allocation-free.
    pub fn unsupported(edit: &EditState) -> Sections {
        let detail = &edit.detail;
        Sections {
            tone: edit.tone.clarity != 0.0,
            color: edit.color.scalars.defringe != 0.0,
            detail: detail.lateral_ca != [0.0; 2]
                || detail.noise_reduction != 0.0
                || detail.sharpening_amount != 0.0,
            finishing: edit.finishing.grain_amount != 0.0,
            custom_stack: edit
                .custom_stack
                .iter()
                .any(|n| n.effective_enabled() && n.opacity > 0.0),
            ..Sections::NONE
        }
    }
    /// Compile only the basic stages. Reject active effects not implemented by this
    /// renderer rather than silently dropping them (see [`Self::unsupported`]).
    /// Opaque unknown nodes stay muted.
    ///
    /// ```
    /// use filter_core::{cpu_eval::BasicAdjustments, edit::EditState};
    ///
    /// let mut edit = EditState::default();
    /// edit.calibration.exposure = 1.0;
    /// assert!(BasicAdjustments::new(&edit).is_ok());
    /// // Grain is part of the edit model but not of this renderer.
    /// edit.finishing.grain_amount = 0.2;
    /// assert!(BasicAdjustments::new(&edit).is_err());
    /// ```
    pub fn new(edit: &EditState) -> Result<Self, ModelError> {
        edit.validate()?;
        if Self::unsupported(edit).any() {
            return Err(ModelError(
                "edit contains effects outside the basic renderer".into(),
            ));
        }
        let curves = CurveLut::new(&edit.curves).map(Arc::new);
        let rows = basic_rows(edit, curves.is_some());
        let lut = lut_stage(&edit.finishing);
        let vignette = vignette_stage(edit);
        let finish = finish_rows(lut.as_ref(), vignette.as_ref());
        Ok(Self {
            rows,
            curves,
            lut,
            vignette,
            finish,
        })
    }
    /// Exposure-only snapshot. Like EditState, accepts finite EV in [-5, 5].
    pub fn exposure(ev: f32) -> Result<Self, ModelError> {
        let mut edit = EditState::default();
        edit.calibration.exposure = ev;
        Self::new(&edit)
    }
    /// Sixteen vec4 rows, matching `BasicParams` in working.wgsl (256 bytes).
    /// Rows 0-2 are the channel mixer (or monochrome) folded into white balance.
    /// Row 4 lane 3 flags active curves; row 5 lanes 2/3 flag any perceptual
    /// (tone or color) and any tone control; rows 6-11 are the HSL mixer and
    /// rows 12-14 are the grading wheels and row 15 holds the stage flags.
    pub fn uniform_rows(&self) -> &BasicRows {
        &self.rows
    }
    /// Curve tables for the `ToneCurves` uniform, or `None` when the shader
    /// skips the curve stage (its uniform contents are then unused).
    pub fn curves(&self) -> Option<&Arc<CurveLut>> {
        self.curves.as_ref()
    }

    /// The active LUT stage, or `None` when the shader skips it.
    pub fn lut(&self) -> Option<&LutStage> {
        self.lut.as_ref()
    }
    /// The active vignette, or `None` when the shader skips it.
    pub fn vignette(&self) -> Option<&VignetteStage> {
        self.vignette.as_ref()
    }
    /// True when no stage changes any pixel: the uniform rows match the exposure-free
    /// neutral snapshot and no LUT or vignette is active. Callers must not decide
    /// neutrality from `uniform_rows()` alone.
    pub fn is_neutral(&self) -> bool {
        static NEUTRAL_ROWS: std::sync::OnceLock<BasicRows> = std::sync::OnceLock::new();
        self.lut.is_none()
            && self.vignette.is_none()
            && self.curves.is_none()
            && self.rows == *NEUTRAL_ROWS.get_or_init(|| Self::default().rows)
    }
    /// `FinishParams` rows for the GPU, from which the CPU stages also read their
    /// parameters so both sides use identical f32 values. Computed once in `new`.
    pub fn finish_rows(&self) -> FinishRows {
        self.finish
    }

    /// Position-independent evaluation. Only valid without an active vignette;
    /// use [`Self::pixel_at`] for image pixels.
    ///
    /// # Panics
    /// Debug builds panic when a vignette is active.
    pub fn pixel(&self, pixel: [f32; 4]) -> [f32; 4] {
        debug_assert!(
            self.vignette.is_none(),
            "the vignette needs a pixel position; use pixel_at"
        );
        self.pixel_perturbed(pixel, [0.0; 3])
    }
    /// Evaluate the pixel whose centre is at normalized source coordinates `uv`
    /// (`(x + 0.5) / width`, `(y + 0.5) / height` in full-resolution pixels) of an
    /// image of `frame` = `[width, height]` source pixels.
    pub fn pixel_at(&self, pixel: [f32; 4], uv: [f32; 2], frame: [f32; 2]) -> [f32; 4] {
        let rgba = self.pixel_perturbed(pixel, [0.0; 3]);
        if self.vignette.is_none() {
            return rgba;
        }
        let rgb = self.vignette_stage([rgba[0], rgba[1], rgba[2]], uv, frame);
        [rgb[0], rgb[1], rgb[2], rgba[3]]
    }
    /// `pixel` with every Oklab LMS cube root scaled by `1 + root_error[i]`;
    /// conditioning tests only. Skips the vignette.
    #[doc(hidden)]
    pub fn pixel_perturbed(&self, pixel: [f32; 4], root_error: [f32; 3]) -> [f32; 4] {
        let adjusted = self.adjust_perturbed(pixel, root_error);
        match &self.lut {
            None => adjusted,
            Some(stage) => {
                let rgb = self.lut_stage(stage, [adjusted[0], adjusted[1], adjusted[2]]);
                [rgb[0], rgb[1], rgb[2], adjusted[3]]
            }
        }
    }
    /// Vignette gain at `uv` of a `frame`-sized image, matching `vignette_gain` in
    /// WGSL expression for expression. 1 at the crop centre for the default
    /// midpoint; `1 + amount` at and beyond the end of the ramp.
    pub fn vignette_gain(&self, uv: [f32; 2], frame: [f32; 2]) -> f32 {
        let rows = self.finish_rows();
        vignette_gain(rows[3], rows[4], uv, frame)
    }
    /// Vignette on straight linear Rec.2020: a pure gain, so hue and alpha are
    /// unchanged. Nonfinite colors pass through, as in the LUT stage.
    fn vignette_stage(&self, rgb: [f32; 3], uv: [f32; 2], frame: [f32; 2]) -> [f32; 3] {
        if any_nonfinite3(rgb) {
            return rgb;
        }
        let gain = self.vignette_gain(uv, frame);
        rgb.map(|v| v * gain)
    }
    /// Finishing LUT on straight linear Rec.2020, matching `lut_stage` in WGSL:
    /// encode in mirrored sRGB, clamp the lookup to the domain, interpolate
    /// tetrahedrally, then mix `e + strength * (lookup - clamped)` so values outside
    /// the domain keep their residual at unit slope.
    fn lut_stage(&self, stage: &LutStage, rgb: [f32; 3]) -> [f32; 3] {
        if any_nonfinite3(rgb) {
            return rgb;
        }
        let [dmin, dmax, inv, ..] = self.finish_rows();
        let encoded = rec2020_to_linear_srgb(rgb).map(linear_to_srgb);
        let v: [f32; 3] = std::array::from_fn(|c| encoded[c].max(dmin[c]).min(dmax[c]));
        let t = std::array::from_fn(|c| ((v[c] - dmin[c]) * inv[c]).clamp(0.0, 1.0));
        let looked_up = stage.lut.tetra(t);
        let mixed: [f32; 3] = std::array::from_fn(|c| encoded[c] + dmin[3] * (looked_up[c] - v[c]));
        linear_srgb_to_rec2020(mixed.map(srgb_to_linear))
    }
    /// Every stage before the LUT.
    fn adjust_perturbed(&self, pixel: [f32; 4], root_error: [f32; 3]) -> [f32; 4] {
        let rec2020_to_oklab = |c| rec2020_to_oklab_perturbed(c, root_error);
        let gain = self.rows[3][0];
        let rgb = transform(
            std::array::from_fn(|i| [self.rows[i][0], self.rows[i][1], self.rows[i][2]]),
            [pixel[0] * gain, pixel[1] * gain, pixel[2] * gain],
        );
        let [_, _, perceptual, tone_active] = self.rows[5];
        let rgb = match &self.curves {
            // One Oklab round trip for tone and color, as before curves existed.
            None if perceptual == 0.0 => rgb,
            None => {
                let [l, a, b] = rec2020_to_oklab(rgb);
                oklab_to_rec2020(self.color_stage([self.tone(l), a, b]))
            }
            Some(curves) => {
                let mut rgb = rgb;
                if tone_active != 0.0 {
                    let [l, a, b] = rec2020_to_oklab(rgb);
                    rgb = oklab_to_rec2020([self.tone(l), a, b]);
                }
                rgb = curves.apply(rgb);
                if self.rows[FLAGS][2] != 0.0 {
                    rgb = oklab_to_rec2020(self.color_stage(rec2020_to_oklab(rgb)));
                }
                rgb
            }
        };
        [rgb[0], rgb[1], rgb[2], pixel[3]]
    }
    /// Tone controls applied to Oklab L, matching `tone_lightness` in WGSL.
    fn tone(&self, mut l: f32) -> f32 {
        let [_, brightness, contrast, highlights] = self.rows[3];
        let [shadows, whites, blacks, _] = self.rows[4];
        let mut x = l.clamp(0.0, 1.0);
        l += brightness * 0.5 * x * (1.0 - x);
        x = l.clamp(0.0, 1.0);
        l += contrast * x * (1.0 - x) * (2.0 * x - 1.0);
        x = l.clamp(0.0, 1.0);
        l += shadows * 0.5 * x * (1.0 - x).powi(3);
        x = l.clamp(0.0, 1.0);
        l += highlights * 0.5 * x.powi(3) * (1.0 - x);
        l *= (0.25 * whites * smoothstep(0.5, 1.0, l)).exp2();
        l + 0.05 * blacks * (1.0 - smoothstep(0.0, 0.5, l))
    }
    /// HSL, vibrance/saturation, then grading, on Oklab, matching `color_stage` in WGSL.
    fn color_stage(&self, mut lab: [f32; 3]) -> [f32; 3] {
        if self.rows[FLAGS][0] != 0.0 {
            lab = grading::hsl_apply(lab, &self.rows[HSL_START..HSL_START + HSL_ROWS]);
        }
        if self.rows[5][0] != 0.0 || self.rows[5][1] != 0.0 {
            lab = self.color(lab);
        }
        if self.rows[FLAGS][1] != 0.0 {
            let wheels = &self.rows[GRADE_START..GRADE_START + GRADE_ROWS];
            lab = grading::grade_apply(lab, wheels, self.rows[FLAGS][3]);
        }
        lab
    }
    /// Vibrance/saturation applied to Oklab a/b, matching `color_scale` in WGSL.
    fn color(&self, [l, a, b]: [f32; 3]) -> [f32; 3] {
        let [vibrance, saturation, _, _] = self.rows[5];
        let chroma = a.hypot(b);
        let scale = (1.0 + saturation) * (1.0 + vibrance * (1.0 - (chroma / 0.4).clamp(0.0, 1.0)));
        [l, a * scale, b * scale]
    }
    /// Evaluate a whole `width`-wide row-major image with rayon; alpha is copied
    /// unchanged. Pixel positions come from the index, so the vignette renders.
    ///
    /// # Panics
    /// Panics if `pixels.len()` is not a multiple of a nonzero `width`.
    pub fn apply(&self, pixels: &mut [[f32; 4]], width: usize) {
        assert!(width > 0 && pixels.len().is_multiple_of(width));
        let height = pixels.len() / width;
        let frame = [width as f32, height as f32];
        pixels
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                for (x, p) in row.iter_mut().enumerate() {
                    *p = self.pixel_at(*p, pixel_uv(x as u32, y as u32, frame), frame);
                }
            });
    }
}
/// Normalized centre of integer source pixel `(x, y)` of a `frame`-sized image,
/// computed exactly as the GPU paths do: `(f32(x) + 0.5) / width`.
pub fn pixel_uv(x: u32, y: u32, frame: [f32; 2]) -> [f32; 2] {
    [(x as f32 + 0.5) / frame[0], (y as f32 + 0.5) / frame[1]]
}
/// `FinishParams` rows for the active LUT and vignette stages (zero rows when
/// a stage is skipped). See [`BasicAdjustments::finish_rows`].
fn finish_rows(lut: Option<&LutStage>, vignette: Option<&VignetteStage>) -> FinishRows {
    let mut rows = [[0.0; 4]; FINISH_ROWS];
    if let Some(stage) = lut {
        let (min, max) = (stage.lut.domain_min(), stage.lut.domain_max());
        let inv = std::array::from_fn::<f32, 3, _>(|c| 1.0 / (max[c] - min[c]));
        rows[0] = [min[0], min[1], min[2], stage.strength];
        rows[1] = [max[0], max[1], max[2], 1.0];
        rows[2] = [inv[0], inv[1], inv[2], (stage.lut.size() - 1) as f32];
    }
    if let Some(v) = vignette {
        // Ramp over normalized radius: starts at `midpoint * (1 - feather)` and
        // ends at `midpoint + (1 - midpoint) * feather`, at least
        // VIGNETTE_MIN_RAMP wide. Computed in f64, narrowed once.
        let (m, f) = (f64::from(v.midpoint), f64::from(v.feather));
        let lo = m * (1.0 - f);
        let hi = (m + (1.0 - m) * f).max(lo + f64::from(VIGNETTE_MIN_RAMP));
        let [l, t, r, b] = v.crop.map(f64::from);
        rows[3] = [v.amount, lo as f32, (1.0 / (hi - lo)) as f32, v.roundness];
        rows[4] = [
            ((l + r) * 0.5) as f32,
            ((t + b) * 0.5) as f32,
            (2.0 / (r - l)) as f32,
            (2.0 / (b - t)) as f32,
        ];
    }
    rows
}

/// See [`BasicAdjustments::vignette_gain`]. `v` and `crop` are `finish_rows()`
/// rows 3 and 4. Radius is 1 at the crop corners: an ellipse following the crop
/// at roundness 0, a circle at +1 and a rounded square (max norm) at -1.
fn vignette_gain(v: [f32; 4], crop: [f32; 4], uv: [f32; 2], frame: [f32; 2]) -> f32 {
    let dx = (uv[0] - crop[0]) * crop[2];
    let dy = (uv[1] - crop[1]) * crop[3];
    // Crop aspect in pixels: half extents are 1 / crop.zw in normalized units.
    let aspect = (crop[3] / crop[2]) * (frame[0] / frame[1]);
    let ellipse = (dx * dx + dy * dy).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
    let ax = dx * aspect;
    let circle = (ax * ax + dy * dy).sqrt() / (aspect * aspect + 1.0).sqrt();
    let square = dx.abs().max(dy.abs());
    let round = v[3];
    let r = if round >= 0.0 {
        ellipse + round * (circle - ellipse)
    } else {
        ellipse - round * (square - ellipse)
    };
    let t = ((r - v[1]) * v[2]).clamp(0.0, 1.0);
    1.0 + v[0] * (t * t * (3.0 - 2.0 * t))
}
fn smoothstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
