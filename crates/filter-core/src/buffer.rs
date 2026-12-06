use crate::edit::ModelError;
use half::f16;

/// Immutable source storage; alpha is straight, RGB is linear Rec.2020/D65.
#[derive(Clone, Debug)]
pub struct ImageBuffer {
    width: u32,
    height: u32,
    pixels: Vec<[f16; 4]>,
}
/// Add `pixel` with `weight` to area sums, premultiplied by its alpha clamped
/// to `[0, 1]`. Fully transparent pixels, whose hidden RGB may be anything
/// including NaN/Inf, and non-finite channels contribute nothing, so they
/// cannot bleed into edges. Sums are `[r * a, g * a, b * a, a]`.
pub fn accumulate_premultiplied(sum: &mut [f64; 4], pixel: [f16; 4], weight: f64) {
    let p = pixel.map(f16::to_f64);
    let alpha = if p[3].is_finite() {
        p[3].clamp(0.0, 1.0)
    } else {
        0.0
    };
    if alpha <= 0.0 {
        return;
    }
    for c in 0..3 {
        if p[c].is_finite() {
            sum[c] += p[c] * alpha * weight;
        }
    }
    sum[3] += alpha * weight;
}

/// A straight-alpha pixel from area sums whose weights total `area`. Zero
/// alpha gives zero RGB; alpha is clamped to `[0, 1]`.
pub fn unpremultiply(sum: [f64; 4], area: f64) -> [f16; 4] {
    let alpha = sum[3];
    let color = |c: usize| f16::from_f64(if alpha > 0.0 { sum[c] / alpha } else { 0.0 });
    [
        color(0),
        color(1),
        color(2),
        f16::from_f64((alpha / area).clamp(0.0, 1.0)),
    ]
}

impl ImageBuffer {
    pub fn new(width: u32, height: u32, pixels: Vec<[f16; 4]>) -> Result<Self, ModelError> {
        let count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| ModelError("image dimensions overflow".into()))?;
        let empty = width == 0 || height == 0;
        if empty || pixels.len() != count {
            return Err(ModelError("invalid image dimensions or pixel count".into()));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn pixels(&self) -> &[[f16; 4]] {
        &self.pixels
    }

    /// Alpha-weighted mean over the source area `xs` x `ys` (pixel units),
    /// whose total area is `area`. Hidden, non-finite and out-of-range values
    /// are handled as in [`Self::proxy`].
    fn area_sample(&self, (x0, x1): (f64, f64), (y0, y1): (f64, f64), area: f64) -> [f16; 4] {
        let mut sum = [0.0_f64; 4];
        for iy in y0.floor() as u32..(y1.ceil() as u32).min(self.height) {
            let row = iy as usize * self.width as usize;
            let wy = y1.min(f64::from(iy + 1)) - y0.max(f64::from(iy));
            for ix in x0.floor() as u32..(x1.ceil() as u32).min(self.width) {
                let weight = (x1.min(f64::from(ix + 1)) - x0.max(f64::from(ix))) * wy;
                accumulate_premultiplied(&mut sum, self.pixels[row + ix as usize], weight);
            }
        }
        unpremultiply(sum, area)
    }
    /// Exact area reduction in linear light, weighted by alpha to avoid dark fringes.
    /// Rows are computed in parallel; each output pixel sums in a fixed order, so
    /// the result does not depend on the thread count. As in export resizing,
    /// alpha is clamped to [0, 1], non-finite alpha counts as transparent, and
    /// hidden or non-finite color never bleeds into the result.
    pub fn proxy(&self, max_edge: u32) -> Self {
        use rayon::prelude::*;
        let max_edge = max_edge.max(1);
        let scale = (max_edge as f64 / self.width.max(self.height) as f64).min(1.0);
        if scale == 1.0 {
            return self.clone();
        }
        let w = (self.width as f64 * scale).round().max(1.0) as u32;
        let h = (self.height as f64 * scale).round().max(1.0) as u32;
        let sx = self.width as f64 / w as f64;
        let sy = self.height as f64 / h as f64;
        let mut pixels = vec![[f16::ZERO; 4]; w as usize * h as usize];
        pixels
            .par_chunks_mut(w as usize)
            .enumerate()
            .for_each(|(y, row)| {
                let rows = (y as f64 * sy, (y + 1) as f64 * sy);
                for (x, out) in row.iter_mut().enumerate() {
                    *out = self.area_sample((x as f64 * sx, (x + 1) as f64 * sx), rows, sx * sy);
                }
            });
        Self {
            width: w,
            height: h,
            pixels,
        }
    }
}
#[cfg(test)]
#[path = "../tests/unit/buffer_tests.rs"]
mod tests;
