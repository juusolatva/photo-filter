//! Concrete edit parameters. Basic calibration, tone (except clarity), tone curves,
//! vibrance, saturation, the HSL mixer, grading, the channel mixer or monochrome and
//! the Finishing `.cube` LUT (`lut`, `lut_strength`) and vignette render today; grain
//! and the other sections reserve their preset contracts.
//!
//! `EditState` serialization is unversioned and only presets write it. A preset that
//! embeds a LUT is schema v2 so that older readers reject it instead of dropping the
//! unknown `finishing.lut` key silently.
use crate::grading::MIXER_LIMIT;
use crate::lut::LutSlot;
use crate::pipeline::FilterNode;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Interactive stacks are bounded independently of their encoded preset size.
pub const MAX_STACK_NODES: usize = 256;
/// Estimated in-memory bytes of a whole custom stack. Opaque payloads make node
/// count alone too weak: repeated appends could otherwise retain gigabytes.
pub const MAX_STACK_BYTES: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelError(pub String);
impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ModelError {}

/// Pins working space and algorithms. Unknown versions must never render as v1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum ProcessVersion {
    #[default]
    V1,
}
impl TryFrom<u32> for ProcessVersion {
    type Error = ModelError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::V1),
            _ => Err(ModelError(format!("unsupported process version {value}"))),
        }
    }
}
impl From<ProcessVersion> for u32 {
    fn from(version: ProcessVersion) -> Self {
        match version {
            ProcessVersion::V1 => 1,
        }
    }
}

pub(crate) trait Validate {
    fn validate(&self) -> Result<(), ModelError>;
}
impl Validate for f32 {
    fn validate(&self) -> Result<(), ModelError> {
        if self.is_finite() {
            Ok(())
        } else {
            Err(ModelError("non-finite edit parameter".into()))
        }
    }
}
impl Validate for bool {
    fn validate(&self) -> Result<(), ModelError> {
        Ok(())
    }
}
impl<T: Validate, const N: usize> Validate for [T; N] {
    fn validate(&self) -> Result<(), ModelError> {
        self.iter().try_for_each(Validate::validate)
    }
}

// Keep defaults and patch fields together so adding a concrete parameter cannot
// accidentally omit its selective merge or full-preset capture behavior.
macro_rules! section {
    ($state:ident, $patch:ident { $($field:ident: $ty:ty = $default:expr),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct $state { $(pub $field: $ty,)* }
        impl Default for $state {
            fn default() -> Self { Self { $($field: $default,)* } }
        }
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct $patch {
            $(#[serde(skip_serializing_if = "Option::is_none")]
            pub $field: Option<$ty>,)*
        }
        #[allow(clippy::clone_on_copy)]
        impl $state {
            pub(crate) fn merge(&mut self, patch: &$patch) {
                $(if let Some(value) = &patch.$field { self.$field = value.clone(); })*
            }
            pub(crate) fn patch(&self) -> $patch {
                $patch { $($field: Some(self.$field.clone()),)* }
            }
        }
        impl Validate for $state {
            fn validate(&self) -> Result<(), ModelError> {
                $(self.$field.validate().map_err(|e| ModelError(format!("{}.{}: {e}", stringify!($state), stringify!($field))))?;)*
                Ok(())
            }
        }
    };
}

// Temperature/tint are relative shifts from D65, rather than source-camera Kelvin.
section!(
    Calibration,
    CalibrationPatch {
        exposure: f32 = 0.0,
        temperature: f32 = 0.0,
        tint: f32 = 0.0,
    }
);
section!(
    Tone,
    TonePatch {
        brightness: f32 = 0.0,
        contrast: f32 = 0.0,
        highlights: f32 = 0.0,
        shadows: f32 = 0.0,
        whites: f32 = 0.0,
        blacks: f32 = 0.0,
        clarity: f32 = 0.0,
    }
);
section!(
    Detail,
    DetailPatch {
        lateral_ca: [f32; 2] = [0.0; 2],
        noise_reduction: f32 = 0.0,
        sharpening_amount: f32 = 0.0,
        sharpening_radius: f32 = 1.0,
        sharpening_threshold: f32 = 0.0,
    }
);
section!(
    Finishing,
    FinishingPatch {
        vignette_amount: f32 = 0.0,
        vignette_midpoint: f32 = 0.5,
        vignette_roundness: f32 = 0.0,
        vignette_feather: f32 = 0.5,
        grain_amount: f32 = 0.0,
        grain_size: f32 = 1.0,
        grain_roughness: f32 = 0.5,
        lut: LutSlot = LutSlot::None,
        lut_strength: f32 = 1.0,
    }
);

/// Channel curves replace all control points together. Endpoints are fixed in x;
/// y may extend to [`CURVE_Y_RANGE`] for HDR and out-of-gamut values. See
/// `crate::curve` for evaluation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Curve(pub Vec<[f32; 2]>);
impl Default for Curve {
    fn default() -> Self {
        Self(vec![[0.0, 0.0], [1.0, 1.0]])
    }
}
/// Allowed control-point y range, in encoded sRGB units.
pub const CURVE_Y_RANGE: std::ops::RangeInclusive<f32> = -1.0..=2.0;
impl Validate for Curve {
    fn validate(&self) -> Result<(), ModelError> {
        let endpoints =
            self.0.first().map(|p| p[0]) == Some(0.0) && self.0.last().map(|p| p[0]) == Some(1.0);
        if !(2..=1024).contains(&self.0.len()) || !endpoints {
            return Err(ModelError(
                "curve needs 2..=1024 points with x endpoints 0 and 1".into(),
            ));
        }
        for point in &self.0 {
            point.validate()?;
            if !CURVE_Y_RANGE.contains(&point[1]) {
                return Err(ModelError(
                    "curve y coordinates must be within -1..=2".into(),
                ));
            }
        }
        if self.0.windows(2).any(|p| p[0][0] >= p[1][0]) {
            return Err(ModelError(
                "curve x coordinates must increase strictly".into(),
            ));
        }
        Ok(())
    }
}
section!(
    Curves,
    CurvesPatch {
        master: Curve = Curve::default(),
        red: Curve = Curve::default(),
        green: Curve = Curve::default(),
        blue: Curve = Curve::default(),
    }
);

/// Each present band/wheel is replaced as a unit; omitted entries are retained.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HslBand {
    pub hue: f32,
    pub saturation: f32,
    pub lightness: f32,
}
impl Validate for HslBand {
    fn validate(&self) -> Result<(), ModelError> {
        [self.hue, self.saturation, self.lightness].validate()
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GradingWheel {
    pub hue: f32,
    pub chroma: f32,
    pub lightness: f32,
}
impl Validate for GradingWheel {
    fn validate(&self) -> Result<(), ModelError> {
        [self.hue, self.chroma, self.lightness].validate()
    }
}
section!(
    ColorScalars,
    ColorScalarsPatch {
        vibrance: f32 = 0.0,
        saturation: f32 = 0.0,
        channel_mixer: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        monochrome: bool = false,
        defringe: f32 = 0.0,
        grading_balance: f32 = 0.0,
    }
);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Color {
    #[serde(flatten)]
    pub scalars: ColorScalars,
    /// Red, orange, yellow, green, aqua, blue, purple, magenta.
    pub hsl: [HslBand; 8],
    /// Shadows, midtones, highlights.
    pub grading: [GradingWheel; 3],
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorPatch {
    #[serde(flatten)]
    pub scalars: ColorScalarsPatch,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hsl: Option<[Option<HslBand>; 8]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grading: Option<[Option<GradingWheel>; 3]>,
}
/// Replace each entry of `targets` whose patch entry is set.
fn merge_entries<T: Clone, const N: usize>(targets: &mut [T; N], patch: Option<&[Option<T>; N]>) {
    let Some(patch) = patch else { return };
    for (target, entry) in targets.iter_mut().zip(patch) {
        if let Some(entry) = entry {
            *target = entry.clone();
        }
    }
}
impl Color {
    pub(crate) fn merge(&mut self, patch: &ColorPatch) {
        self.scalars.merge(&patch.scalars);
        merge_entries(&mut self.hsl, patch.hsl.as_ref());
        merge_entries(&mut self.grading, patch.grading.as_ref());
    }
    pub(crate) fn patch(&self) -> ColorPatch {
        ColorPatch {
            scalars: self.scalars.patch(),
            hsl: Some(self.hsl.clone().map(Some)),
            grading: Some(self.grading.clone().map(Some)),
        }
    }
}
impl Calibration {
    fn validate_ranges(&self) -> Result<(), ModelError> {
        within("calibration.exposure", self.exposure, -5.0..=5.0)?;
        within("calibration.temperature", self.temperature, -1.0..=1.0)?;
        within("calibration.tint", self.tint, -1.0..=1.0)
    }
}
impl Tone {
    /// Clarity is not rendered yet and stays finite-only (it is signed).
    fn validate_ranges(&self) -> Result<(), ModelError> {
        within("tone.brightness", self.brightness, -1.0..=1.0)?;
        within("tone.contrast", self.contrast, -1.0..=1.0)?;
        within("tone.highlights", self.highlights, -1.0..=1.0)?;
        within("tone.shadows", self.shadows, -1.0..=1.0)?;
        within("tone.whites", self.whites, -1.0..=1.0)?;
        within("tone.blacks", self.blacks, -1.0..=1.0)
    }
}
impl Detail {
    /// Not rendered yet: only sign constraints whose meaning is settled (as for
    /// `KnownOp::FilmGrain`); upper bounds wait for the spatial filters. Lateral
    /// CA is signed and stays finite-only.
    fn validate_ranges(&self) -> Result<(), ModelError> {
        non_negative("detail.noise_reduction", self.noise_reduction)?;
        non_negative("detail.sharpening_amount", self.sharpening_amount)?;
        positive("detail.sharpening_radius", self.sharpening_radius)?;
        non_negative("detail.sharpening_threshold", self.sharpening_threshold)
    }
}
impl Finishing {
    fn validate_ranges(&self) -> Result<(), ModelError> {
        within("finishing.lut_strength", self.lut_strength, 0.0..=1.0)?;
        within(
            "finishing.vignette_amount",
            self.vignette_amount,
            -1.0..=1.0,
        )?;
        within(
            "finishing.vignette_midpoint",
            self.vignette_midpoint,
            0.0..=1.0,
        )?;
        within(
            "finishing.vignette_roundness",
            self.vignette_roundness,
            -1.0..=1.0,
        )?;
        within(
            "finishing.vignette_feather",
            self.vignette_feather,
            0.0..=1.0,
        )?;
        // Grain is not rendered yet; same constraints as `KnownOp::FilmGrain`.
        non_negative("finishing.grain_amount", self.grain_amount)?;
        positive("finishing.grain_size", self.grain_size)?;
        within("finishing.grain_roughness", self.grain_roughness, 0.0..=1.0)
    }
}
fn non_negative(name: &str, value: f32) -> Result<(), ModelError> {
    if value >= 0.0 {
        return Ok(());
    }
    Err(ModelError(format!("{name} must not be negative")))
}
fn positive(name: &str, value: f32) -> Result<(), ModelError> {
    if value > 0.0 {
        return Ok(());
    }
    Err(ModelError(format!("{name} must be greater than 0")))
}
/// Range check for a finite value, naming the offending field.
fn within(name: &str, value: f32, range: std::ops::RangeInclusive<f32>) -> Result<(), ModelError> {
    if range.contains(&value) {
        return Ok(());
    }
    let (lo, hi) = (range.start(), range.end());
    let signed = |v: &f32| {
        if *v == 0.0 {
            "0".to_string()
        } else {
            format!("{v:+}")
        }
    };
    Err(ModelError(format!(
        "{name} must be between {} and {}",
        signed(lo),
        signed(hi)
    )))
}
impl HslBand {
    fn validate_range(&self, index: usize) -> Result<(), ModelError> {
        for (field, value) in [
            ("hue", self.hue),
            ("saturation", self.saturation),
            ("lightness", self.lightness),
        ] {
            within(&format!("color.hsl[{index}].{field}"), value, -1.0..=1.0)?;
        }
        Ok(())
    }
}
impl GradingWheel {
    fn validate_range(&self, index: usize) -> Result<(), ModelError> {
        let name = |field: &str| format!("color.grading[{index}].{field}");
        within(&name("hue"), self.hue, 0.0..=1.0)?;
        within(&name("chroma"), self.chroma, 0.0..=1.0)?;
        within(&name("lightness"), self.lightness, -1.0..=1.0)
    }
}
impl Color {
    fn validate_mixer(&self) -> Result<(), ModelError> {
        let limit = MIXER_LIMIT;
        for (r, row) in self.scalars.channel_mixer.iter().enumerate() {
            for (c, value) in row.iter().enumerate() {
                within(
                    &format!("color.channel_mixer[{r}][{c}]"),
                    *value,
                    -limit..=limit,
                )?;
            }
        }
        Ok(())
    }
}
impl Validate for Color {
    fn validate(&self) -> Result<(), ModelError> {
        self.scalars.validate()?;
        self.hsl.validate()?;
        self.grading.validate()?;
        self.hsl
            .iter()
            .enumerate()
            .try_for_each(|(i, band)| band.validate_range(i))?;
        self.grading
            .iter()
            .enumerate()
            .try_for_each(|(i, wheel)| wheel.validate_range(i))?;
        within(
            "color.grading_balance",
            self.scalars.grading_balance,
            -1.0..=1.0,
        )?;
        within("color.vibrance", self.scalars.vibrance, -1.0..=1.0)?;
        within("color.saturation", self.scalars.saturation, -1.0..=1.0)?;
        self.validate_mixer()
    }
}

/// Normalized [left, top, right, bottom]. v1 keeps the full image; the vignette is
/// already defined relative to this rectangle (see `cpu_eval::vignette_gain`), so a
/// later crop tool keeps the meaning of saved edits.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropRect(pub [f32; 4]);
impl Default for CropRect {
    fn default() -> Self {
        Self([0.0, 0.0, 1.0, 1.0])
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EditState {
    // Required on deserialization: silently defaulting a missing algorithm version
    // would make an unversioned sidecar look safe to render.
    pub process_version: ProcessVersion,
    #[serde(default)]
    pub crop: CropRect,
    #[serde(default)]
    pub calibration: Calibration,
    #[serde(default)]
    pub tone: Tone,
    #[serde(default)]
    pub curves: Curves,
    #[serde(default)]
    pub color: Color,
    #[serde(default)]
    pub detail: Detail,
    #[serde(default)]
    pub finishing: Finishing,
    #[serde(default)]
    pub custom_stack: Vec<FilterNode>,
}
impl<'de> Deserialize<'de> for EditState {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            process_version: ProcessVersion,
            #[serde(default)]
            crop: CropRect,
            #[serde(default)]
            calibration: Calibration,
            #[serde(default)]
            tone: Tone,
            #[serde(default)]
            curves: Curves,
            #[serde(default)]
            color: Color,
            #[serde(default)]
            detail: Detail,
            #[serde(default)]
            finishing: Finishing,
            #[serde(default)]
            custom_stack: Vec<FilterNode>,
        }
        let wire = Wire::deserialize(deserializer)?;
        let edit = Self {
            process_version: wire.process_version,
            crop: wire.crop,
            calibration: wire.calibration,
            tone: wire.tone,
            curves: wire.curves,
            color: wire.color,
            detail: wire.detail,
            finishing: wire.finishing,
            custom_stack: wire.custom_stack,
        };
        edit.validate().map_err(serde::de::Error::custom)?;
        Ok(edit)
    }
}
impl Finishing {
    /// The four vignette controls: amount, midpoint, roundness, feather.
    pub fn vignette(&self) -> [f32; 4] {
        [
            self.vignette_amount,
            self.vignette_midpoint,
            self.vignette_roundness,
            self.vignette_feather,
        ]
    }
    /// Reset the four vignette controls, keeping grain and the LUT.
    pub fn reset_vignette(&mut self) {
        let neutral = Self::default();
        self.vignette_amount = neutral.vignette_amount;
        self.vignette_midpoint = neutral.vignette_midpoint;
        self.vignette_roundness = neutral.vignette_roundness;
        self.vignette_feather = neutral.vignette_feather;
    }
}
impl EditState {
    /// Reset only the controls currently exposed by the basic-adjustment panel.
    /// Preserve curves, clarity, grading, detail, finishing and custom nodes.
    ///
    /// ```
    /// use filter_core::edit::EditState;
    ///
    /// let mut edit = EditState::default();
    /// edit.calibration.exposure = 1.0;
    /// edit.tone.clarity = 0.3;
    /// edit.curves.master.0[1][1] = 0.6;
    /// assert!(!edit.basic_is_neutral());
    /// edit.reset_basic();
    /// assert!(edit.basic_is_neutral());
    /// assert_eq!(edit.tone.clarity, 0.3);
    /// assert_eq!(edit.curves.master.0[1][1], 0.6);
    /// ```
    pub fn reset_basic(&mut self) {
        self.calibration = Calibration::default();
        self.tone = Tone {
            clarity: self.tone.clarity,
            ..Tone::default()
        };
        self.color.scalars.vibrance = 0.0;
        self.color.scalars.saturation = 0.0;
    }

    /// Whether every control [`Self::reset_basic`] resets is already neutral.
    pub fn basic_is_neutral(&self) -> bool {
        self.calibration == Calibration::default()
            && Tone {
                clarity: self.tone.clarity,
                ..Tone::default()
            } == self.tone
            && self.color.scalars.vibrance == 0.0
            && self.color.scalars.saturation == 0.0
    }

    /// Reset only the eight HSL mixer bands.
    pub fn reset_hsl(&mut self) {
        self.color.hsl = Default::default();
    }

    /// Reset the channel mixer to the identity and switch monochrome off.
    pub fn reset_mixer(&mut self) {
        let neutral = ColorScalars::default();
        self.color.scalars.channel_mixer = neutral.channel_mixer;
        self.color.scalars.monochrome = false;
    }

    /// Set a black-and-white response: all three mixer rows equal to `weights`
    /// (linear sRGB primaries) and monochrome on, so `Y * M == weights`.
    pub fn apply_bw_response(&mut self, weights: [f32; 3]) {
        self.color.scalars.channel_mixer = [weights; 3];
        self.color.scalars.monochrome = true;
    }

    /// Reset the three grading wheels and the balance control.
    pub fn reset_grading(&mut self) {
        self.color.grading = Default::default();
        self.color.scalars.grading_balance = 0.0;
    }

    /// Approximate in-memory size, including curve points, node names and opaque
    /// operation payloads. Used to bound retained copies such as undo history;
    /// allocator overhead and spare capacity are not counted.
    pub fn estimated_bytes(&self) -> usize {
        let curves = [
            &self.curves.master,
            &self.curves.red,
            &self.curves.green,
            &self.curves.blue,
        ]
        .iter()
        .map(|curve| std::mem::size_of_val(curve.0.as_slice()))
        .sum::<usize>();
        std::mem::size_of::<Self>()
            + curves
            + stack_bytes(&self.custom_stack)
            + self.finishing.lut.estimated_bytes()
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        if self.crop != CropRect::default() {
            return Err(ModelError("v1 supports only the full-image crop".into()));
        }
        // Finite checks per field, then each section's ranges, naming the field.
        self.calibration.validate()?;
        self.calibration.validate_ranges()?;
        self.tone.validate()?;
        self.tone.validate_ranges()?;
        self.curves.validate()?;
        self.color.validate()?;
        self.detail.validate()?;
        self.detail.validate_ranges()?;
        self.finishing.validate()?;
        self.finishing.validate_ranges()?;
        check_stack_limits(&[&self.custom_stack])?;
        let mut ids = std::collections::HashSet::new();
        for node in &self.custom_stack {
            node.validate()?;
            if !ids.insert(node.id) {
                return Err(ModelError("duplicate custom-stack node ID".into()));
            }
        }
        Ok(())
    }
}

/// Fails when `parts`, taken together as one custom stack, would exceed
/// [`MAX_STACK_NODES`] or [`MAX_STACK_BYTES`].
pub(crate) fn check_stack_limits(parts: &[&[FilterNode]]) -> Result<(), ModelError> {
    if parts.iter().map(|nodes| nodes.len()).sum::<usize>() > MAX_STACK_NODES {
        return Err(ModelError(format!(
            "custom stack exceeds {MAX_STACK_NODES} nodes"
        )));
    }
    if parts.iter().map(|nodes| stack_bytes(nodes)).sum::<usize>() > MAX_STACK_BYTES {
        return Err(ModelError(format!(
            "custom stack exceeds {} MiB in memory",
            MAX_STACK_BYTES >> 20
        )));
    }
    Ok(())
}

/// Estimated bytes of stack nodes, including names and opaque payloads.
fn stack_bytes(nodes: &[FilterNode]) -> usize {
    nodes
        .iter()
        .map(|node| {
            std::mem::size_of::<FilterNode>()
                + node.name.len()
                + match &node.op {
                    crate::pipeline::FilterOp::Known(_) => 0,
                    crate::pipeline::FilterOp::Unknown(raw) => json_bytes(raw),
                }
        })
        .sum()
}

/// Heap estimate for an opaque JSON value, walked iteratively so that values
/// built without serde_json's parse depth limit cannot overflow the stack.
fn json_bytes(root: &serde_json::Value) -> usize {
    use serde_json::Value;
    let mut total = 0;
    let mut pending = vec![root];
    while let Some(value) = pending.pop() {
        total += std::mem::size_of::<Value>();
        match value {
            Value::String(text) => total += text.len(),
            Value::Array(items) => pending.extend(items),
            Value::Object(map) => {
                for (key, item) in map {
                    total += std::mem::size_of::<String>() + key.len();
                    pending.push(item);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    total
}
