// One original straight-alpha source pixel, independent of viewport minification,
// and its centre in normalized source coordinates (xy) with the source size (zw).
struct ProbePixel { color: vec4<f32>, place: vec4<f32> }
@group(0) @binding(0) var<uniform> probe: ProbePixel;
@group(0) @binding(1) var<uniform> params: BasicParams;
struct ProbeResult { linear: vec4<f32>, status: vec4<u32> }
@group(0) @binding(2) var<storage, read_write> result: ProbeResult;
@compute @workgroup_size(1)
fn main() {
    result.linear = vec4(0.0);
    result.status = vec4(0u);
    let pixel = probe.color;
    if pixel.a <= 0.0 { result.status.x = 1u; return; }
    if any_nonfinite4(pixel) { result.status.x = 2u; return; }
    let output = vec4(output_linear_srgb(apply_basic(pixel, params, probe.place.xy, probe.place.zw).rgb), pixel.a);
    if any_nonfinite4(output) { result.status.x = 2u; return; }
    result.linear = clamp(output, vec4(0.0), vec4(1.0));
}
