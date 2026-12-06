//! Tile geometry: export tile plans and copying source regions to textures.
use anyhow::{Result, ensure};
use filter_core::ImageBuffer;
use half::f16;

pub(crate) const PIXEL_BYTES: u64 = 8;
const BAND_BUDGET: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
impl Tile {
    /// The whole of `image`.
    pub fn whole(image: &ImageBuffer) -> Self {
        Self {
            x: 0,
            y: 0,
            width: image.width(),
            height: image.height(),
        }
    }
    /// Whether this tile is nonempty and lies inside `image`.
    pub fn lies_within(&self, image: &ImageBuffer) -> bool {
        let fits = |start: u32, len: u32, limit: u32| {
            len > 0 && start.checked_add(len).is_some_and(|end| end <= limit)
        };
        fits(self.x, self.width, image.width()) && fits(self.y, self.height, image.height())
    }
    pub(crate) fn extent(&self) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width: self.width,
            height: self.height,
            depth_or_array_layers: 1,
        }
    }
}

/// Copy the pixels of `tile`, which must lie within `image`, row by row.
pub(crate) fn region_pixels(image: &ImageBuffer, tile: Tile) -> Result<Vec<[f16; 4]>> {
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(tile.width as usize * tile.height as usize)?;
    for y in tile.y..tile.y + tile.height {
        let start = y as usize * image.width() as usize + tile.x as usize;
        pixels.extend_from_slice(&image.pixels()[start..start + tile.width as usize]);
    }
    Ok(pixels)
}

/// Fill a whole `Rgba16Float` texture with tightly packed `pixels`.
pub(crate) fn write_region(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[[f16; 4]]) {
    let size = texture.size();
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(pixels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.width * PIXEL_BYTES as u32),
            rows_per_image: Some(size.height),
        },
        size,
    );
}

/// Tiles respect granted texture/buffer limits and bound a CPU row band to 32 MiB
/// (or one scanline for exceptionally wide images). No full-image GPU allocation.
#[derive(Clone, Debug)]
pub struct TilePlan {
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
}
impl TilePlan {
    pub fn new(width: u32, height: u32, limits: &wgpu::Limits, max_edge: u32) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && max_edge > 0,
            "Invalid tile dimensions"
        );
        // Narrow the tile too when even a single preferred-width row will not fit.
        let buffer_width = (limits.max_buffer_size / 256 * 256 / PIXEL_BYTES)
            .min(u64::from(u32::MAX / 256 * 256 / 8)) as u32;
        let dispatch_edge = (u64::from(limits.max_compute_workgroups_per_dimension) * 8)
            .min(u64::from(u32::MAX)) as u32;
        let edge = max_edge
            .min(limits.max_texture_dimension_2d)
            .min(dispatch_edge);
        let tile_width = width.min(edge).min(buffer_width);
        ensure!(tile_width > 0, "Device cannot allocate 2D textures");
        let stride = padded_stride(tile_width);
        let buffer_rows = limits.max_buffer_size / stride;
        ensure!(
            buffer_rows > 0,
            "Device buffer limit cannot hold one padded tile row"
        );
        let band_rows = (BAND_BUDGET / (u64::from(width) * PIXEL_BYTES)).max(1);
        let tile_height = u64::from(height.min(edge)).min(buffer_rows).min(band_rows) as u32;
        Ok(Self {
            width,
            height,
            tile_width,
            tile_height,
        })
    }

    pub fn tiles(&self) -> impl Iterator<Item = Tile> + '_ {
        (0..self.height)
            .step_by(self.tile_height as usize)
            .flat_map(move |y| {
                (0..self.width)
                    .step_by(self.tile_width as usize)
                    .map(move |x| Tile {
                        x,
                        y,
                        width: self.tile_width.min(self.width - x),
                        height: self.tile_height.min(self.height - y),
                    })
            })
    }

    /// Fails unless the plan was made for `source`'s dimensions, so no band
    /// can have uncovered (blank) pixels.
    pub(crate) fn check_source(&self, source: &ImageBuffer) -> Result<()> {
        ensure!(
            (self.width, self.height) == (source.width(), source.height()),
            "Tile plan is for {}x{}, but the source is {}x{}",
            self.width,
            self.height,
            source.width(),
            source.height()
        );
        Ok(())
    }

    pub fn tile_count(&self) -> u64 {
        u64::from(self.width.div_ceil(self.tile_width))
            * u64::from(self.height.div_ceil(self.tile_height))
    }
}

pub(crate) fn padded_stride(width: u32) -> u64 {
    (u64::from(width) * PIXEL_BYTES).div_ceil(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
        * u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

#[cfg(test)]
#[path = "../tests/unit/tile_tests.rs"]
mod tests;
