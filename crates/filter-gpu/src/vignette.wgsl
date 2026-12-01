// Vignette stage: FinishParams rows 3-4 (`finish`, declared in stages.wgsl).
// Crop-relative vignette gain. Mirrors cpu_eval::vignette_gain expression for
// expression (explicit sqrt and mixes rather than `length`/`mix`, whose
// implementations may differ by adapter). `uv` is the pixel centre in normalized
// source coordinates and `frame` the full source size in pixels (for the aspect).
// The normalized radius is 1 at the crop corners: an ellipse following the crop at
// roundness 0, a circle at +1 and a max-norm square at -1.
fn vignette_gain(uv: vec2<f32>, frame: vec2<f32>) -> f32 {
    let v = finish.vignette;
    let d = (uv - finish.crop.xy) * finish.crop.zw;
    let aspect = (finish.crop.w / finish.crop.z) * (frame.x / frame.y);
    let ellipse = sqrt(d.x * d.x + d.y * d.y) * 0.70710678118654752;
    let ax = d.x * aspect;
    let circle = sqrt(ax * ax + d.y * d.y) / sqrt(aspect * aspect + 1.0);
    let square = max(abs(d.x), abs(d.y));
    var r: f32;
    if v.w >= 0.0 {
        r = ellipse + v.w * (circle - ellipse);
    } else {
        r = ellipse - v.w * (square - ellipse);
    }
    let t = clamp((r - v.y) * v.z, 0.0, 1.0);
    return 1.0 + v.x * (t * t * (3.0 - 2.0 * t));
}
// Straight linear Rec.2020 in and out: a pure gain, so hue and alpha are
// unchanged. Nonfinite colors pass through, as in the LUT stage.
fn vignette_stage(rgb: vec3<f32>, uv: vec2<f32>, frame: vec2<f32>) -> vec3<f32> {
    if any_nonfinite3(rgb) { return rgb; }
    return rgb * vignette_gain(uv, frame);
}
