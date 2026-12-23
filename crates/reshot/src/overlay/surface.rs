//! The editing surface above the dimmed frame, as a grid of tiles. Every change (a committed
//! edit, a live gesture moving, an undo) marks a rectangle damaged; only the tiles under it
//! are re-rasterised and re-uploaded. A full-desktop selection on 4K would otherwise push the
//! whole 25 MB frame to the GPU on every mouse move.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use gpui_kit::{Bounds, Pixels, RenderImage, Window, point, px, size};
use reshot_core::document;
use reshot_core::editor::Editor;
use reshot_core::skia::{Bitmap, Color, IRect, Rect};

use super::frame_image;

const TILE: i32 = 256;

#[derive(Default)]
pub struct Surface {
    tiles: HashMap<(i32, i32), Arc<RenderImage>>,
    /// Tiles to paint anew. Kept one by one: the ends of a long arrow, or the four edges of a
    /// rectangle, would otherwise take everything between them along.
    damaged: BTreeSet<(i32, i32)>,
    /// Images replaced since the last frame; freed from gpui's atlas on the next paint.
    stale: Vec<Arc<RenderImage>>,
    /// One tile's pixels, painted into again and again.
    scratch: Option<Bitmap>,
}

impl Surface {
    pub fn damage(&mut self, areas: impl IntoIterator<Item = IRect>) {
        for r in areas.into_iter().filter(|r| !r.is_empty()) {
            for ty in r.top.max(0) / TILE..=(r.bottom - 1).max(0) / TILE {
                for tx in r.left.max(0) / TILE..=(r.right - 1).max(0) / TILE {
                    self.damaged.insert((tx, ty));
                }
            }
        }
    }

    /// Re-rasterises damaged tiles. Tiles that come out fully transparent are dropped.
    pub fn update(&mut self, editor: &mut Editor) {
        let (w, h) = (editor.width(), editor.height());
        for (tx, ty) in std::mem::take(&mut self.damaged) {
            let r = IRect::from_xywh(tx * TILE, ty * TILE, TILE.min(w - tx * TILE), TILE.min(h - ty * TILE));
            if r.width() <= 0 || r.height() <= 0 {
                continue;
            }
            let bmp = self.scratch.get_or_insert_with(|| document::new_bitmap(TILE, TILE));
            bmp.erase_color(Color::TRANSPARENT);
            document::with_canvas(bmp, |c| {
                c.translate((-r.left as f32, -r.top as f32));
                c.clip_rect(Rect::from_irect(r), None, false);
                editor.paint(c);
            });
            let old = if is_empty(bmp) {
                self.tiles.remove(&(tx, ty))
            } else {
                let rb = bmp.row_bytes();
                let img = frame_image::from_premultiplied_bgra(r.width() as u32, r.height() as u32, rb, document::pixels(bmp));
                self.tiles.insert((tx, ty), img)
            };
            self.stale.extend(old);
        }
    }

    /// What to paint this frame: images to free from the atlas, and every tile with its
    /// logical bounds relative to the window. Taken out so it can move into a canvas closure.
    pub fn prepare(&mut self, scale: f32) -> SurfaceFrame {
        let tiles = self
            .tiles
            .iter()
            .map(|(&(tx, ty), img)| {
                let s = img.size(0);
                let b: Bounds<Pixels> = Bounds::new(
                    point(px((tx * TILE) as f32 / scale), px((ty * TILE) as f32 / scale)),
                    size(px(s.width.0 as f32 / scale), px(s.height.0 as f32 / scale)),
                );
                (b, img.clone())
            })
            .collect();
        SurfaceFrame { stale: std::mem::take(&mut self.stale), tiles }
    }

    /// Frees every tile from the atlas, when the overlay goes away.
    pub fn release(&mut self, window: &mut Window) {
        for (_, img) in self.tiles.drain() {
            let _ = window.drop_image(img);
        }
        for img in self.stale.drain(..) {
            let _ = window.drop_image(img);
        }
    }
}

pub struct SurfaceFrame {
    stale: Vec<Arc<RenderImage>>,
    tiles: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
}

impl SurfaceFrame {
    pub fn paint(self, origin: gpui_kit::Point<Pixels>, window: &mut Window) {
        for img in self.stale {
            let _ = window.drop_image(img);
        }
        for (b, img) in self.tiles {
            let b = Bounds::new(point(origin.x + b.origin.x, origin.y + b.origin.y), b.size);
            let _ = window.paint_image(b, b, Default::default(), img, 0, false);
        }
    }
}

/// Premultiplied, so a transparent pixel is all zeros.
fn is_empty(b: &Bitmap) -> bool {
    document::pixels(b).as_chunks::<16>().0.iter().all(|px| u128::from_ne_bytes(*px) == 0)
}
