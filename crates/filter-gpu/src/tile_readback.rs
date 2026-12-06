//! Row-padded, asynchronous readback of one rendered tile.
use crate::tile::{Tile, padded_stride};
use anyhow::{Context, Result, bail, ensure};
use filter_core::ImageBuffer;
use half::f16;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// A validated tile's padded readback layout and its mappable buffer.
pub(crate) struct Readback {
    tile: Tile,
    stride: u64,
    buffer: wgpu::Buffer,
}
impl Readback {
    /// Check `tile` against `source` and the granted device limits, then
    /// allocate its readback buffer.
    pub(crate) fn new(device: &wgpu::Device, source: &ImageBuffer, tile: Tile) -> Result<Self> {
        ensure!(
            tile.lies_within(source),
            "Tile lies outside the source image"
        );
        let limits = device.limits();
        let stride = padded_stride(tile.width);
        let size = stride
            .checked_mul(u64::from(tile.height))
            .context("Tile buffer size overflow")?;
        ensure!(
            tile.width.max(tile.height) <= limits.max_texture_dimension_2d
                && size <= limits.max_buffer_size
                && stride <= u64::from(u32::MAX),
            "Tile exceeds granted device limits"
        );
        let groups = limits.max_compute_workgroups_per_dimension;
        ensure!(
            tile.width.div_ceil(8) <= groups && tile.height.div_ceil(8) <= groups,
            "Tile exceeds granted compute dispatch limits"
        );
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            tile,
            stride,
            buffer,
        })
    }
    /// Record the copy of the rendered tile into the readback buffer.
    pub(crate) fn copy_from(&self, encoder: &mut wgpu::CommandEncoder, output: &wgpu::Texture) {
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride as u32),
                    rows_per_image: Some(self.tile.height),
                },
            },
            self.tile.extent(),
        );
    }
    /// Start mapping after submission; see [`PendingTile`].
    pub(crate) fn start_mapping(self) -> PendingTile {
        let (tx, ready) = mpsc::sync_channel(1);
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        PendingTile {
            tile: self.tile,
            buffer: self.buffer,
            ready,
            stride: self.stride as usize,
        }
    }
}
/// Poll the device with PollType::Poll, then call try_read until ready. No blocking calls.
pub struct PendingTile {
    tile: Tile,
    buffer: wgpu::Buffer,
    ready: Receiver<Result<(), wgpu::BufferAsyncError>>,
    stride: usize,
}
impl PendingTile {
    pub fn try_read(&mut self) -> Result<Option<Vec<[f16; 4]>>> {
        match self.ready.try_recv() {
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                bail!("Tile readback callback disconnected or result already consumed")
            }
            Ok(result) => result.context("GPU tile mapping failed")?,
        }
        let mut pixels = Vec::new();
        if let Err(error) =
            pixels.try_reserve_exact(self.tile.width as usize * self.tile.height as usize)
        {
            // The mapping succeeded, so release it before reporting.
            self.buffer.unmap();
            return Err(error).context("Could not allocate tile pixels");
        }
        let mapped = self.buffer.slice(..).get_mapped_range()?;
        for row in mapped.chunks_exact(self.stride) {
            // Explicit little-endian decoding avoids depending on mapped pointer alignment.
            for pixel in row[..self.tile.width as usize * 8].as_chunks::<8>().0 {
                pixels.push(std::array::from_fn(|c| {
                    f16::from_le_bytes([pixel[c * 2], pixel[c * 2 + 1]])
                }));
            }
        }
        drop(mapped);
        self.buffer.unmap();
        Ok(Some(pixels))
    }
}
