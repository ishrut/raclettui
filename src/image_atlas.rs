//! Atlas of image tiles, next to the glyph atlas.
//!
//! Images are shown as cell sized tiles (see [`crate::placeholder`]), so they
//! fit the slot design of the glyph atlas: an RGBA texture of cell sized
//! slots, read in the shader with one integer texel fetch per pixel. There
//! is no sampling and no filtering, a tile is shown exactly as uploaded.
//!
//! - The texture is only created once an image is shown.
//! - Tiles are uploaded on first use. Consecutive tiles of an image row that
//!   land in consecutive slots of an atlas row are one rectangle of the
//!   source, uploaded with a single copy straight from the image's pixels.
//! - When the atlas is full, the slots of tiles not on screen are evicted.
//! - Tiles of images that were dropped are forgotten; their slots are
//!   reclaimed once no cell shows them.
//! - Images made to be released drop their pixels once every tile is
//!   uploaded; a tile needed after that marks the image lost.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::atlas::{AtlasFull, AtlasTexture};
use crate::images::{self, ImageData, Pixels};

/// Width of the atlas texture in pixels.
const ATLAS_WIDTH: u32 = 4096;
/// Upper bound of the atlas height, 4096 * 8192 RGBA is 128 MiB.
const ATLAS_MAX: u32 = 8192;
/// Initial height in slot rows.
const INITIAL_ROWS: u32 = 8;

/// An image the atlas holds tiles of.
struct Resident {
    image: Weak<ImageData>,
    /// The image's pixels, or a copy resampled to this atlas' cell size;
    /// `None` once released.
    pixels: Option<Arc<Pixels>>,
}

/// Tiles waiting to be uploaded: `len` consecutive tiles of row `row`
/// starting at column `col`, going to consecutive slots from `slot`.
struct Strip {
    pixels: Arc<Pixels>,
    row: u32,
    col: u32,
    slot: u32,
    len: u32,
}

pub(crate) struct ImageAtlas {
    texture: Option<AtlasTexture>,
    /// Bound while there is no texture.
    empty: wgpu::TextureView,
    slots_per_row: u32,
    max_rows: u32,
    cell_w: u32,
    cell_h: u32,
    /// Slot of each uploaded tile, keyed by `(image id, row, col)`.
    tiles: HashMap<(u32, u32, u32), u32>,
    resident: HashMap<u32, Resident>,
    pending: Vec<Strip>,
    /// Incremented whenever the texture is replaced.
    pub generation: u64,
    /// Number of evictions, for tests.
    pub evictions: u32,
}

impl ImageAtlas {
    pub fn new(device: &wgpu::Device, cell_w: u32, cell_h: u32) -> Self {
        let max_dim = device.limits().max_texture_dimension_2d;
        let slots_per_row = (ATLAS_WIDTH.min(max_dim) / cell_w.max(1)).max(1);
        let max_rows = (ATLAS_MAX.min(max_dim) / cell_h.max(1)).max(1);
        let empty = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Empty Image Atlas"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture: None,
            empty,
            slots_per_row,
            max_rows,
            cell_w: cell_w.max(1),
            cell_h: cell_h.max(1),
            tiles: HashMap::new(),
            resident: HashMap::new(),
            pending: Vec::new(),
            generation: 0,
            evictions: 0,
        }
    }

    pub fn slots_per_row(&self) -> u32 {
        self.slots_per_row
    }

    pub fn view(&self) -> &wgpu::TextureView {
        self.texture.as_ref().map_or(&self.empty, |t| &t.view)
    }

    /// Bytes of GPU memory used by the texture.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn memory(&self) -> u64 {
        self.texture.as_ref().map_or(4, |t| {
            u64::from(t.texture.width()) * u64::from(t.texture.height()) * u64::from(t.bytes_per_pixel)
        })
    }

    /// Shrinks the atlas to `slots_per_row * max_rows` slots, for tests
    /// of a full atlas. Only before the first tile.
    #[cfg(all(test, feature = "image"))]
    pub fn limit(&mut self, slots_per_row: u32, max_rows: u32) {
        assert!(self.texture.is_none());
        self.slots_per_row = slots_per_row;
        self.max_rows = max_rows;
    }

    /// Number of tiles in the atlas, for tests.
    #[cfg(all(test, feature = "image"))]
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    /// Slot of tile `(row, col)` of image `id`, uploading it if needed.
    /// `None` if the image doesn't exist (anymore) or has no such tile.
    pub fn lookup(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        id: u32,
        (row, col): (u32, u32),
    ) -> Result<Option<u32>, AtlasFull> {
        let alive = self.resident.get(&id).is_some_and(|r| r.image.strong_count() > 0);
        if alive && let Some(&slot) = self.tiles.get(&(id, row, col)) {
            return Ok(Some(slot));
        }
        let pixels = if alive {
            let resident = &self.resident[&id];
            match &resident.pixels {
                Some(pixels) => pixels.clone(),
                // released, and a tile is needed again (it was evicted)
                None => {
                    if let Some(image) = resident.image.upgrade() {
                        image.mark_lost();
                    }
                    return Ok(None);
                }
            }
        } else {
            // never seen, or dropped and the id possibly reused
            self.forget(id);
            let Some(image) = images::get(id) else {
                return Ok(None);
            };
            let Some(source) = image.pixels() else {
                // released after another window uploaded it
                image.mark_lost();
                return Ok(None);
            };
            let pixels = if source.cell == (self.cell_w, self.cell_h) { source } else { Arc::new(source.resample((self.cell_w, self.cell_h))) };
            self.resident.insert(id, Resident { image: Arc::downgrade(&image), pixels: Some(pixels.clone()) });
            pixels
        };
        if row >= pixels.rows || col >= pixels.cols {
            return Ok(None);
        }

        let (cell_h, slots_per_row) = (self.cell_h, self.slots_per_row);
        let texture = match &mut self.texture {
            Some(texture) => texture,
            none => {
                self.generation += 1;
                none.insert(AtlasTexture::new(
                    device,
                    wgpu::TextureFormat::Rgba8Unorm,
                    slots_per_row * self.cell_w,
                    cell_h,
                    INITIAL_ROWS.min(self.max_rows),
                    self.max_rows,
                ))
            }
        };
        let slot = texture.alloc(device, queue, cell_h, slots_per_row, &mut self.generation)?;
        self.tiles.insert((id, row, col), slot);

        // extend the last strip if this tile continues it in both the image and the atlas
        if let Some(last) = self.pending.last_mut()
            && Arc::ptr_eq(&last.pixels, &pixels)
            && last.row == row
            && last.col + last.len == col
            && last.slot + last.len == slot
            && slot % slots_per_row != 0
        {
            last.len += 1;
        } else {
            self.pending.push(Strip { pixels, row, col, slot, len: 1 });
        }
        Ok(Some(slot))
    }

    /// Forgets the tiles of image `id`. Their slots are reclaimed by the next eviction.
    fn forget(&mut self, id: u32) {
        if self.resident.remove(&id).is_some() {
            self.tiles.retain(|key, _| key.0 != id);
        }
    }

    /// Evicts every tile whose slot is not in `live` (the slots of the cells
    /// on screen). Returns the number of freed slots.
    pub fn evict_unused(&mut self, live: impl Iterator<Item = u32>) -> usize {
        let Some(texture) = &mut self.texture else {
            return 0;
        };
        self.evictions += 1;
        let mut is_live = vec![false; texture.next as usize];
        for slot in live {
            if let Some(live) = is_live.get_mut(slot as usize) {
                *live = true;
            }
        }
        self.tiles.retain(|_, slot| is_live[*slot as usize]);
        let before = texture.free.len();
        texture.free = (0..texture.next).rev().filter(|&slot| !is_live[slot as usize]).collect();
        texture.free.len().saturating_sub(before)
    }

    /// Drops the pixels of images made to be released once all their
    /// tiles are uploaded.
    fn release_uploaded(&mut self) {
        let mut counts: HashMap<u32, u32> = HashMap::new();
        for (id, resident) in &mut self.resident {
            let Some(pixels) = &resident.pixels else { continue };
            let Some(image) = resident.image.upgrade().filter(|i| i.release) else { continue };
            if counts.is_empty() {
                for key in self.tiles.keys() {
                    *counts.entry(key.0).or_default() += 1;
                }
            }
            if counts.get(id).copied().unwrap_or(0) >= pixels.rows * pixels.cols {
                resident.pixels = None;
                image.release_pixels();
            }
        }
    }

    /// Uploads the pending tiles and drops the pixels of dropped images.
    pub fn flush(&mut self, queue: &wgpu::Queue) -> usize {
        let mut bytes = 0;
        if let Some(texture) = &self.texture {
            for strip in self.pending.drain(..) {
                let pixels = &strip.pixels;
                let stride = pixels.width() * 4;
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: strip.slot % self.slots_per_row * self.cell_w,
                            y: strip.slot / self.slots_per_row * self.cell_h,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &pixels.rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: u64::from(strip.row * self.cell_h * stride + strip.col * self.cell_w * 4),
                        bytes_per_row: Some(stride),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d { width: strip.len * self.cell_w, height: self.cell_h, depth_or_array_layers: 1 },
                );
                bytes += (strip.len * self.cell_w * self.cell_h * 4) as usize;
            }
        }
        self.pending.clear();
        self.release_uploaded();
        if self.resident.values().any(|r| r.image.strong_count() == 0) {
            self.resident.retain(|_, r| r.image.strong_count() > 0);
            let resident = &self.resident;
            self.tiles.retain(|key, _| resident.contains_key(&key.0));
        }
        bytes
    }
}
