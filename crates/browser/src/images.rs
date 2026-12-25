//! Decoding raster and SVG images into premultiplied BGRA.

use std::sync::Arc;

const MAX_IMAGE_SIDE: u32 = 8192;
/// SVG is drawn above its natural size so that it stays sharp when scaled.
const SVG_SCALE: f32 = 2.0;

#[derive(Clone)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// Size in CSS pixels, as the page sees it.
    pub natural: (f32, f32),
    pub pixels: Arc<Vec<u8>>,
}

impl Decoded {
    /// The shape of this image filled with one colour, for `mask-image`.
    pub fn tinted(&self, [r, g, b, a]: [u8; 4]) -> Decoded {
        let mul = |c: u8, k: u8| ((u16::from(c) * u16::from(k) + 127) / 255) as u8;
        let pixels = self
            .pixels
            .chunks_exact(4)
            .flat_map(|p| {
                let alpha = mul(p[3], a);
                [mul(b, alpha), mul(g, alpha), mul(r, alpha), alpha]
            })
            .collect();
        Decoded { pixels: Arc::new(pixels), ..self.clone() }
    }
}

pub fn decode(data: &[u8]) -> Option<Decoded> {
    raster(data).or_else(|| svg(data))
}

fn raster(data: &[u8]) -> Option<Decoded> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut pixels = rgba.into_raw();
    // Premultiplied BGRA for WebRender.
    for p in pixels.chunks_exact_mut(4) {
        let a = u16::from(p[3]);
        let mul = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
        (p[0], p[1], p[2]) = (mul(p[2]), mul(p[1]), mul(p[0]));
    }
    Some(Decoded { width, height, natural: (width as f32, height as f32), pixels: Arc::new(pixels) })
}

/// Text inside SVG is not drawn.
pub fn svg(data: &[u8]) -> Option<Decoded> {
    use resvg::{tiny_skia, usvg};
    if data.len() > 4 << 20 {
        return None;
    }
    let mut resolvers = usvg::Resolvers::default();
    // Web content must not read local files through `<image href>`.
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &resolvers).ok()?;
    let size = tree.size();
    let largest = size.width().max(size.height());
    let scale = SVG_SCALE.min(2048.0 / largest);
    let (width, height) = ((size.width() * scale).ceil() as u32, (size.height() * scale).ceil() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(width.max(1), height.max(1))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut pixels = pixmap.take();
    pixels.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    Some(Decoded { width: width.max(1), height: height.max(1), natural: (size.width(), size.height()), pixels: Arc::new(pixels) })
}

#[cfg(test)]
mod tests {
    #[test]
    fn svg_decodes_and_masks_tint() {
        let image = super::decode(b"<svg xmlns='http://www.w3.org/2000/svg' width='4' height='2'><rect width='4' height='2'/></svg>").unwrap();
        assert_eq!(image.natural, (4.0, 2.0));
        assert_eq!(&image.tinted([10, 20, 30, 255]).pixels[..4], &[30, 20, 10, 255]);
    }
}
