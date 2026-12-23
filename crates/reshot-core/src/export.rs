//! Turns a selection of the composited frame into output pixels (SPEC §11). The selection can
//! be any shape: pixels outside the shape become transparent, which the PNG keeps, on the
//! clipboard as well as on disk.

use skia_safe::{
    AlphaType, Bitmap, ColorType, EncodedImageFormat, IRect, ImageInfo, Matrix, Path, images,
    jpeg_encoder, png_encoder,
};

use crate::document::{self, CaptureDocument};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpg,
    Webp,
}

impl ImageFormat {
    /// From the settings value or a file extension; unknown means PNG.
    pub fn parse(s: &str) -> Self {
        match s.trim().trim_start_matches('.').to_lowercase().as_str() {
            "jpg" | "jpeg" => ImageFormat::Jpg,
            "webp" => ImageFormat::Webp,
            _ => ImageFormat::Png,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpg => "jpg",
            ImageFormat::Webp => "webp",
        }
    }
}

/// A finished picture that can be handed to another thread.
pub struct Raster(Bitmap);

// SAFETY: a skia bitmap is bound to no thread; it only must not be shared between them, and
// `new` takes the only handle to these pixels over.
unsafe impl Send for Raster {}

impl Raster {
    /// `bitmap` must not share its pixels with another one.
    fn new(bitmap: Bitmap) -> Self {
        Self(bitmap)
    }

    pub fn into_bitmap(self) -> Bitmap {
        self.0
    }
}

/// Wraps a tightly or loosely packed BGRA frame as a premultiplied skia bitmap (copying it).
pub fn bitmap_from_bgra(width: i32, height: i32, stride: usize, bgra: &[u8]) -> Bitmap {
    let mut b = document::new_bitmap(width, height);
    let rb = b.row_bytes();
    let row = width as usize * 4;
    let dst = document::pixels_mut(&mut b);
    for y in 0..height as usize {
        dst[y * rb..y * rb + row].copy_from_slice(&bgra[y * stride..y * stride + row]);
    }
    b
}

/// [`bitmap_from_bgra`] for a copy that is made on another thread.
pub fn raster_from_bgra(width: i32, height: i32, stride: usize, bgra: &[u8]) -> Raster {
    Raster::new(bitmap_from_bgra(width, height, stride, bgra))
}

/// Crops `region` out of base + document, keeping only what lies inside `shape` (given in
/// frame coordinates); everything else is transparent. `shape = None` keeps the whole rect.
pub fn crop_masked(
    base: &Bitmap,
    doc: &CaptureDocument,
    region: IRect,
    shape: Option<&Path>,
) -> Raster {
    // Composited at the region's size, then drawn once through the shape, so the anti-aliased
    // edge of the shape is applied to the finished pixels exactly once.
    let composite = doc.render_composite_region(base, region);
    let Some(p) = shape else { return Raster::new(composite) };
    let mut out = document::new_bitmap(region.width().max(1), region.height().max(1));
    document::with_canvas(&mut out, |c| {
        c.translate((-region.left as f32, -region.top as f32));
        c.clip_path(p, None, true);
        c.draw_image(document::into_image(composite), (region.left, region.top), None);
    });
    Raster::new(out)
}

/// Encodes a bitmap. `quality` (1..100) applies to JPG and WebP. JPG has no alpha, so
/// transparent areas are flattened onto black, as every JPEG encoder does.
pub fn encode(bitmap: &Bitmap, format: ImageFormat, quality: i32) -> Option<Vec<u8>> {
    let quality = quality.clamp(1, 100) as u32;
    let pixmap = bitmap.pixmap();
    let mut data = Vec::new();
    let ok = match format {
        ImageFormat::Png => {
            png_encoder::encode(pixmap, &mut data, &png_encoder::Options::default())
        }
        ImageFormat::Jpg => jpeg_encoder::encode(
            pixmap,
            &mut data,
            &jpeg_encoder::Options {
                quality,
                ..Default::default()
            },
        ),
        // The prebuilt Skia ships without its WebP encoder, so libwebp does it: lossy at the
        // configured quality, alpha kept, as the C# build produced.
        ImageFormat::Webp => {
            let mut rgba = to_unpremul_bgra(bitmap);
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let encoded =
                webp::Encoder::from_rgba(&rgba, bitmap.width() as u32, bitmap.height() as u32)
                    .encode(quality as f32);
            data.extend_from_slice(&encoded);
            true
        }
    };
    ok.then_some(data)
}

/// A PNG made in a fraction of the time, for the clipboard: the next `Ctrl+V` may come at once,
/// and how large the picture is there does not matter.
pub fn encode_quickly(bitmap: &Bitmap) -> Option<Vec<u8>> {
    let mut options = png_encoder::Options::default();
    options.z_lib_level = 1;
    options.filter_flags = png_encoder::FilterFlag::SUB;
    let mut data = Vec::new();
    png_encoder::encode(bitmap.pixmap(), &mut data, &options).then_some(data)
}

/// The bitmap scaled down, keeping its aspect ratio, so neither side exceeds `max_side`; a
/// bitmap that already fits comes back as a copy at its own size. For uploads, where a whole
/// 4K frame only costs time and the receiving service shrinks it anyway.
pub fn fit_within(bitmap: &Bitmap, max_side: i32) -> Bitmap {
    let (w, h) = (bitmap.width().max(1), bitmap.height().max(1));
    let longest = w.max(h);
    if longest <= max_side.max(1) {
        let mut copy = document::new_bitmap(w, h);
        document::with_canvas(&mut copy, |c| {
            c.draw_image(bitmap.as_image(), (0, 0), None);
        });
        return copy;
    }
    let k = max_side.max(1) as f32 / longest as f32;
    let (sw, sh) = (((w as f32 * k).round() as i32).max(1), ((h as f32 * k).round() as i32).max(1));
    let mut out = document::new_bitmap(sw, sh);
    document::with_canvas(&mut out, |c| {
        c.draw_image_rect_with_sampling_options(
            bitmap.as_image(),
            None,
            skia_safe::Rect::from_wh(sw as f32, sh as f32),
            skia_safe::SamplingOptions::new(skia_safe::FilterMode::Linear, skia_safe::MipmapMode::Linear),
            &skia_safe::Paint::default(),
        );
    });
    out
}

/// Unpremultiplied tight BGRA copy, for consumers that do not understand premultiplied alpha.
pub fn to_unpremul_bgra(bitmap: &Bitmap) -> Vec<u8> {
    let info = ImageInfo::new(
        bitmap.dimensions(),
        ColorType::BGRA8888,
        AlphaType::Unpremul,
        None,
    );
    let mut out = vec![0u8; bitmap.width() as usize * bitmap.height() as usize * 4];
    let image = images::raster_from_bitmap(bitmap).expect("bitmap has pixels");
    image.read_pixels(
        &info,
        &mut out,
        info.min_row_bytes(),
        (0, 0),
        skia_safe::image::CachingHint::Allow,
    );
    out
}

/// A path scaled and moved, for converting a selection between coordinate spaces.
pub fn transformed(path: &Path, m: &Matrix) -> Path {
    path.make_transform(m)
}

pub fn encoded_format(format: ImageFormat) -> EncodedImageFormat {
    match format {
        ImageFormat::Png => EncodedImageFormat::PNG,
        ImageFormat::Jpg => EncodedImageFormat::JPEG,
        ImageFormat::Webp => EncodedImageFormat::WEBP,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skia_safe::{Color, Rect};

    #[test]
    fn crop_outside_the_shape_is_transparent() {
        let base = document::new_bitmap(40, 40);
        base.erase_color(Color::RED);
        let doc = CaptureDocument::new(40, 40);
        let oval = Path::oval(Rect::from_ltrb(10.0, 10.0, 30.0, 30.0), None);
        let out = crop_masked(&base, &doc, IRect::from_ltrb(10, 10, 30, 30), Some(&oval)).into_bitmap();
        let px = |x: usize, y: usize| {
            let i = y * out.row_bytes() + x * 4;
            document::pixels(&out)[i + 3]
        };
        assert_eq!((out.width(), out.height()), (20, 20));
        assert_eq!(px(10, 10), 255);
        assert_eq!(px(0, 0), 0);
    }

    #[test]
    fn encodes_every_format() {
        let b = document::new_bitmap(8, 8);
        b.erase_color(Color::BLUE);
        let png = encode(&b, ImageFormat::Png, 90).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let jpg = encode(&b, ImageFormat::Jpg, 90).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let webp = encode(&b, ImageFormat::Webp, 90).unwrap();
        assert_eq!(&webp[8..12], b"WEBP");
    }

    #[test]
    fn a_quick_png_holds_the_same_pixels() {
        let mut b = document::new_bitmap(64, 48);
        document::with_canvas(&mut b, |c| {
            let mut p = skia_safe::Paint::default();
            p.set_anti_alias(true);
            p.set_color(Color::from_argb(200, 30, 140, 250));
            c.draw_circle((30.0, 20.0), 17.3, &p);
        });
        let decode = |png: &[u8]| {
            let image = skia_safe::Image::from_encoded(skia_safe::Data::new_copy(png)).unwrap();
            let mut out = document::new_bitmap(image.width(), image.height());
            document::with_canvas(&mut out, |c| {
                c.draw_image(&image, (0, 0), None);
            });
            document::pixels(&out).to_vec()
        };
        assert_eq!(decode(&encode_quickly(&b).unwrap()), decode(&encode(&b, ImageFormat::Png, 100).unwrap()));
    }

    #[test]
    fn fit_within_scales_the_longest_side_and_keeps_small_images() {
        let wide = document::new_bitmap(4000, 1000);
        wide.erase_color(Color::GREEN);
        let out = fit_within(&wide, 2000);
        assert_eq!((out.width(), out.height()), (2000, 500));
        let i = 250 * out.row_bytes() + 1000 * 4;
        assert_eq!(document::pixels(&out)[i + 3], 255, "the content survives the scale");

        let tall = document::new_bitmap(300, 900);
        assert_eq!(fit_within(&tall, 300).dimensions(), (100, 300).into());
        let small = document::new_bitmap(120, 80);
        assert_eq!(fit_within(&small, 2000).dimensions(), (120, 80).into());
    }

    #[test]
    fn format_parsing() {
        assert_eq!(ImageFormat::parse(".JPEG"), ImageFormat::Jpg);
        assert_eq!(ImageFormat::parse("webp"), ImageFormat::Webp);
        assert_eq!(ImageFormat::parse("bmp"), ImageFormat::Png);
    }
}
