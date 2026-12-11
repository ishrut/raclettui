//! Process wide registry of the images shown by placeholder cells.
//!
//! Like kitty's image ids, pixels are "transmitted" once: an image is
//! registered under a 24 bit id and placeholder cells only carry that id
//! (see [`crate::placeholder`]). Every renderer, in any window or thread,
//! looks the pixels up here when a placeholder cell first shows a tile.
//!
//! The registry only holds weak references. An image is removed when the
//! last [`Arc<ImageData>`] (held by the widgets' protocols) is dropped, and
//! renderers then drop its tiles.
//!
//! An image made to be `release`d drops its pixels once a renderer has
//! uploaded every tile: its tiles live on in that renderer's atlas. A
//! renderer that needs them afterwards (another window, an eviction) marks
//! the image lost, and the app makes it again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use crate::placeholder::MAX_ID;

/// Pixels of an image, laid out as a grid of cell sized tiles.
#[derive(Debug)]
pub(crate) struct Pixels {
    /// Size of a cell (and a tile) in pixels.
    pub cell: (u32, u32),
    /// Number of tile columns and rows.
    pub cols: u32,
    pub rows: u32,
    /// `cols * cell.0` by `rows * cell.1` pixels, row by row, premultiplied
    /// sRGB encoded RGBA.
    pub rgba: Box<[u8]>,
}

impl Pixels {
    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.cols * self.cell.0
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.rows * self.cell.1
    }

    /// Bilinear resampling to tiles of `cell` pixels, keeping the number of
    /// tiles. Used when the output scale changed after the image was made.
    pub fn resample(&self, cell: (u32, u32)) -> Self {
        let (sw, sh) = (self.width(), self.height());
        let (dw, dh) = (self.cols * cell.0, self.rows * cell.1);
        let mut rgba = vec![0; (dw * dh * 4) as usize].into_boxed_slice();
        if sw > 0 && sh > 0 {
            // source coordinate and weight of the next sample, per axis
            let axis = |dst: u32, src: u32| -> Vec<(u32, u32, f32)> {
                (0..dst)
                    .map(|d| {
                        let s = ((d as f32 + 0.5) * src as f32 / dst as f32 - 0.5).clamp(0.0, (src - 1) as f32);
                        let s0 = s.floor() as u32;
                        (s0, (s0 + 1).min(src - 1), s - s0 as f32)
                    })
                    .collect()
            };
            let (xs, ys) = (axis(dw, sw), axis(dh, sh));
            let px = |x: u32, y: u32, c: usize| f32::from(self.rgba[((y * sw + x) * 4) as usize + c]);
            for (y, &(y0, y1, fy)) in ys.iter().enumerate() {
                for (x, &(x0, x1, fx)) in xs.iter().enumerate() {
                    let out = (y * dw as usize + x) * 4;
                    for c in 0..4 {
                        let top = px(x0, y0, c) * (1.0 - fx) + px(x1, y0, c) * fx;
                        let bottom = px(x0, y1, c) * (1.0 - fx) + px(x1, y1, c) * fx;
                        rgba[out + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
                    }
                }
            }
        }
        Self { cell, cols: self.cols, rows: self.rows, rgba }
    }
}

/// A registered image. Dropping the last reference unregisters it.
#[derive(Debug)]
pub(crate) struct ImageData {
    pub id: u32,
    /// Its size in tiles, kept when the pixels are released.
    pub cols: u32,
    pub rows: u32,
    pixels: Mutex<Option<Arc<Pixels>>>,
    /// Drop the pixels once a renderer uploaded every tile.
    pub release: bool,
    lost: AtomicBool,
}

impl ImageData {
    /// The pixels, `None` once released.
    pub fn pixels(&self) -> Option<Arc<Pixels>> {
        self.pixels.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Drops the pixels, when the image was made to be released.
    pub fn release_pixels(&self) {
        if self.release {
            *self.pixels.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// A renderer needed the pixels after they were released.
    pub fn mark_lost(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

impl Drop for ImageData {
    fn drop(&mut self) {
        let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        // the id is only reused once this image is gone, so the entry is ours
        if registry.get(&self.id).is_some_and(|weak| weak.strong_count() == 0) {
            registry.remove(&self.id);
        }
    }
}

static REGISTRY: LazyLock<Mutex<HashMap<u32, Weak<ImageData>>>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// Registers `pixels` under a new id; with `release`, they are dropped once
/// a renderer uploaded them.
#[cfg_attr(not(any(test, feature = "image")), allow(dead_code))]
pub(crate) fn register(pixels: Pixels, release: bool) -> Arc<ImageData> {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    // ids wrap around after 16 million images, skipping the ones still alive
    let id = loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) & MAX_ID;
        if id != 0 && registry.get(&id).is_none_or(|weak| weak.strong_count() == 0) {
            break id;
        }
    };
    let data = Arc::new(ImageData { id, cols: pixels.cols, rows: pixels.rows, pixels: Mutex::new(Some(Arc::new(pixels))), release, lost: AtomicBool::new(false) });
    registry.insert(id, Arc::downgrade(&data));
    data
}

/// The image with id `id`, if it is alive.
pub(crate) fn get(id: u32) -> Option<Arc<ImageData>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).get(&id)?.upgrade()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(cell: (u32, u32), cols: u32, rows: u32, value: u8) -> Pixels {
        Pixels { cell, cols, rows, rgba: vec![value; (cols * cell.0 * rows * cell.1 * 4) as usize].into() }
    }

    #[test]
    fn unregistered_on_drop() {
        let data = register(pixels((2, 3), 1, 1, 255), false);
        let id = data.id;
        assert!(get(id).is_some_and(|d| Arc::ptr_eq(&d, &data)));
        let clone = data.clone();
        drop(data);
        assert!(get(id).is_some());
        drop(clone);
        assert!(get(id).is_none());
    }

    #[test]
    fn ids_are_unique() {
        let a = register(pixels((1, 1), 1, 1, 0), false);
        let b = register(pixels((1, 1), 1, 1, 0), false);
        assert_ne!(a.id, b.id);
        assert_ne!(a.id, 0);
    }

    #[test]
    fn released_only_when_asked() {
        let kept = register(pixels((1, 1), 2, 1, 0), false);
        kept.release_pixels();
        assert!(kept.pixels().is_some());
        let released = register(pixels((1, 1), 2, 1, 0), true);
        released.release_pixels();
        assert!(released.pixels().is_none() && (released.cols, released.rows) == (2, 1));
        assert!(!released.is_lost());
        released.mark_lost();
        assert!(released.is_lost());
    }

    #[test]
    fn resample_keeps_tiles_and_flat_colors() {
        let src = pixels((8, 16), 3, 2, 200);
        let dst = src.resample((12, 24));
        assert_eq!((dst.cols, dst.rows, dst.width(), dst.height()), (3, 2, 36, 48));
        assert_eq!(dst.rgba.len(), 36 * 48 * 4);
        assert!(dst.rgba.iter().all(|&v| v == 200));
        let empty = pixels((8, 16), 0, 0, 0).resample((4, 4));
        assert!(empty.rgba.is_empty());
    }
}
