// Shared stage bindings. Every pipeline that includes the pointwise stages binds
// one stage bind group at @group(1) (filter-gpu's `stages` module builds its
// layout); pass-specific resources (source, destination, per-pass parameters)
// live in @group(0). Declared here once so the stage files read these globals
// without each entry point redeclaring them.

// filter-core::curve::CurveLut rows: per-channel (master, red, green, blue)
// slopes below 0 and above 1, then 1024 samples over encoded [0, 1].
struct ToneCurves { lower: vec4<f32>, upper: vec4<f32>, samples: array<vec4<f32>, 1024> }

// Finishing parameters shared by the LUT (lut.wgsl) and vignette (vignette.wgsl)
// stages. Rows come from filter-core::cpu_eval::BasicAdjustments::finish_rows;
// each group is all zero when its stage is skipped.
struct FinishParams {
    dmin: vec4<f32>,     // LUT: xyz domain min, w strength
    dmax: vec4<f32>,     // LUT: xyz domain max, w active (0.0 or 1.0)
    inv: vec4<f32>,      // LUT: xyz 1 / (dmax - dmin), w f32(N - 1)
    vignette: vec4<f32>, // amount (0: inactive), ramp start, 1 / ramp width, roundness
    crop: vec4<f32>,     // crop centre xy and 1 / half extent xy, normalized
}

@group(1) @binding(0) var<uniform> curves: ToneCurves;
// Read only with textureLoad; hardware filtering is never used.
@group(1) @binding(1) var lut_tex: texture_3d<f32>;
@group(1) @binding(2) var<uniform> finish: FinishParams;
