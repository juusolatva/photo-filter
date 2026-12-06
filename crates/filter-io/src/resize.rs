//! Bounded, post-adjustment area reduction in straight linear working space.
use anyhow::{Context, Result, ensure};
use filter_core::buffer::{accumulate_premultiplied, unpremultiply};
use half::f16;
use std::sync::atomic::{AtomicBool, Ordering};

type Pixel = [f16; 4];
const RESIZE_ROW_BYTES: u64 = (2 * size_of::<[f64; 4]>() + size_of::<Pixel>()) as u64;
const RESIZE_ROW_BUDGET: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportResize {
    #[default]
    Full,
    LongEdge(u32),
    Percentage(u32),
}

impl ExportResize {
    /// Reduction only. Round to the nearest pixel, retaining at least one per axis.
    pub fn dimensions(self, width: u32, height: u32) -> Result<(u32, u32)> {
        ensure!(width > 0 && height > 0, "Invalid source dimensions");
        let (numerator, denominator) = match self {
            Self::Full => (1, 1),
            Self::LongEdge(edge) => {
                ensure!(edge > 0, "Long edge must be at least one pixel");
                (edge.min(width.max(height)), width.max(height))
            }
            Self::Percentage(percent) => {
                ensure!((1..=100).contains(&percent), "Percentage must be 1–100");
                (percent, 100)
            }
        };
        let scale = |size| {
            ((u64::from(size) * u64::from(numerator) + u64::from(denominator / 2))
                / u64::from(denominator))
            .max(1) as u32
        };
        Ok((scale(width), scale(height)))
    }
}

/// Consumes nonempty full-width rendered bands and emits one reduced row at a time.
/// Keeps one input band, two f64 output-width rows and one f16 output row.
/// Integer footprint boundaries make overlap weights independent of band/tile edges.
pub struct ResizeBands<'a, I> {
    bands: I,
    source: (u32, u32),
    target: (u32, u32),
    band: Vec<Pixel>,
    offset: usize,
    source_y: u32,
    cached_y: Option<u32>,
    horizontal: Vec<[f64; 4]>,
    sum: Vec<[f64; 4]>,
    output_y: u32,
    done: bool,
    cancel: &'a AtomicBool,
}

impl<'a, I: Iterator<Item = Result<Vec<Pixel>>>> ResizeBands<'a, I> {
    pub fn new(
        bands: I,
        source: (u32, u32),
        target: (u32, u32),
        cancel: &'a AtomicBool,
    ) -> Result<Self> {
        let reduces = |target: u32, source: u32| target > 0 && target <= source;
        ensure!(
            reduces(target.0, source.0) && reduces(target.1, source.1),
            "Resize dimensions must be positive and cannot enlarge the source"
        );
        ensure!(
            u64::from(target.0) * RESIZE_ROW_BYTES <= RESIZE_ROW_BUDGET,
            "Resize row buffers exceed the 64 MiB limit"
        );
        check_cancel(cancel)?;
        let allocate = || -> Result<Vec<[f64; 4]>> {
            let mut row = Vec::new();
            row.try_reserve_exact(target.0 as usize)
                .context("Could not allocate resize row")?;
            row.resize(target.0 as usize, [0.0; 4]);
            Ok(row)
        };
        Ok(Self {
            bands,
            source,
            target,
            band: Vec::new(),
            offset: 0,
            source_y: 0,
            cached_y: None,
            horizontal: allocate()?,
            sum: allocate()?,
            output_y: 0,
            done: false,
            cancel,
        })
    }

    /// Replace the consumed band with the next one from the producer.
    fn next_band(&mut self) -> Result<()> {
        check_cancel(self.cancel)?;
        // Release the consumed band before requesting another GPU row band.
        self.band = Vec::new();
        self.offset = 0;
        self.band = self
            .bands
            .next()
            .context("Too few resize source pixels")??;
        let (len, width) = (self.band.len(), self.source.0 as usize);
        let whole_rows = len > 0 && len.is_multiple_of(width);
        let remaining = (self.source.1 - self.source_y) as usize;
        ensure!(
            whole_rows && len / width <= remaining,
            "Invalid resize source band length"
        );
        Ok(())
    }

    /// Reduce source row `y` horizontally into `self.horizontal`, as
    /// premultiplied sums. Rows must be requested in order; repeats are cached.
    fn horizontal_row(&mut self, y: u32) -> Result<()> {
        if self.cached_y == Some(y) {
            return Ok(());
        }
        ensure!(y == self.source_y, "Out-of-order resize source row");
        if self.offset == self.band.len() {
            self.next_band()?;
        }
        let width = self.source.0 as usize;
        let row = &self.band[self.offset..self.offset + width];
        let (sw, dw) = (u64::from(self.source.0), u64::from(self.target.0));
        let mut taps = 0_u64;
        for (x, result) in self.horizontal.iter_mut().enumerate() {
            let start = x as u64 * sw;
            let mut sum = [0.0; 4];
            for ix in start / dw..(start + sw).div_ceil(dw) {
                check_cancel_every(self.cancel, taps)?;
                taps += 1;
                accumulate_premultiplied(&mut sum, row[ix as usize], overlap(start, sw, ix, dw));
            }
            *result = sum;
        }
        self.offset += width;
        self.source_y += 1;
        self.cached_y = Some(y);
        Ok(())
    }

    fn row(&mut self) -> Result<Vec<Pixel>> {
        check_cancel(self.cancel)?;
        self.sum.fill([0.0; 4]);
        let (sh, dh) = (u64::from(self.source.1), u64::from(self.target.1));
        let start = u64::from(self.output_y) * sh;
        for iy in start / dh..(start + sh).div_ceil(dh) {
            self.horizontal_row(iy as u32)?;
            self.add_horizontal(overlap(start, sh, iy, dh))?;
        }
        let output = self.unpremultiplied_sum()?;
        self.output_y += 1;
        Ok(output)
    }

    /// Add the cached horizontal row to the output sums with `weight`.
    fn add_horizontal(&mut self, weight: f64) -> Result<()> {
        for (x, (sum, row)) in self.sum.iter_mut().zip(&self.horizontal).enumerate() {
            check_cancel_every(self.cancel, x as u64)?;
            for c in 0..4 {
                sum[c] += row[c] * weight;
            }
        }
        Ok(())
    }

    /// The finished output row, back in straight alpha.
    fn unpremultiplied_sum(&self) -> Result<Vec<Pixel>> {
        let mut output = Vec::new();
        output
            .try_reserve_exact(self.target.0 as usize)
            .context("Could not allocate resized output row")?;
        for (x, sum) in self.sum.iter().enumerate() {
            check_cancel_every(self.cancel, x as u64)?;
            // Footprint weights are normalized: the total area is one.
            output.push(unpremultiply(*sum, 1.0));
        }
        Ok(output)
    }
}

/// The fraction of the footprint `start..start + len` covered by source cell
/// `index`, whose cells are `step` wide in the same integer units.
fn overlap(start: u64, len: u64, index: u64, step: u64) -> f64 {
    let covered = (start + len).min((index + 1) * step) - start.max(index * step);
    covered as f64 / len as f64
}

impl<I: Iterator<Item = Result<Vec<Pixel>>>> Iterator for ResizeBands<'_, I> {
    type Item = Result<Vec<Pixel>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let result = if self.output_y < self.target.1 {
            self.row()
        } else {
            self.done = true;
            // Propagate late producer failures rather than publishing a partial render.
            let finish = (|| {
                check_cancel(self.cancel)?;
                ensure!(self.source_y == self.source.1, "Too few resize source rows");
                ensure!(
                    self.bands.next().transpose()?.is_none(),
                    "Unexpected resize source band after final row"
                );
                Ok(())
            })();
            return finish.err().map(Err);
        };
        if result.is_err() {
            self.done = true;
        }
        Some(result)
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), filter_core::Cancelled);
    Ok(())
}

/// Check for cancellation on every 4096th `count`, bounding the cost in
/// inner loops.
fn check_cancel_every(cancel: &AtomicBool, count: u64) -> Result<()> {
    if count.is_multiple_of(4096) {
        check_cancel(cancel)
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/resize_tests.rs"]
mod tests;
