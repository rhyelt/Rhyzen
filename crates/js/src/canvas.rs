//! Canvas 2D rasterisation on the CPU.

use tiny_skia::{BlendMode, FillRule, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

/// Larger canvases are refused to bound memory use.
const MAX_SIDE: u32 = 4096;

pub struct Canvas {
    pub pixmap: Pixmap,
    /// Changes on every draw so the renderer knows to upload again.
    pub revision: u64,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Option<Canvas> {
        let pixmap = Pixmap::new(width.clamp(1, MAX_SIDE), height.clamp(1, MAX_SIDE))?;
        Some(Canvas { pixmap, revision: 0 })
    }
}

pub enum Segment<'a> {
    Op(&'a str),
    Num(f32),
}

pub fn path(segments: &[Segment]) -> Option<Path> {
    let mut b = PathBuilder::new();
    let mut i = 0;
    while i < segments.len() {
        let Segment::Op(op) = segments[i] else { return None };
        i += 1;
        let count = match op {
            "M" | "L" => 2,
            "Q" | "R" => 4,
            "C" => 6,
            "Z" => 0,
            _ => return None,
        };
        let mut n = [0.0f32; 6];
        for slot in n.iter_mut().take(count) {
            let Some(Segment::Num(v)) = segments.get(i) else { return None };
            *slot = *v;
            i += 1;
        }
        match op {
            "M" => b.move_to(n[0], n[1]),
            "L" => b.line_to(n[0], n[1]),
            "Q" => b.quad_to(n[0], n[1], n[2], n[3]),
            "C" => b.cubic_to(n[0], n[1], n[2], n[3], n[4], n[5]),
            "R" => {
                let (x, y) = (n[0].min(n[0] + n[2]), n[1].min(n[1] + n[3]));
                if let Some(r) = Rect::from_xywh(x, y, n[2].abs(), n[3].abs()) {
                    b.push_rect(r);
                }
            }
            _ => b.close(),
        }
    }
    b.finish()
}

pub fn draw(canvas: &mut Canvas, kind: &str, path: &Path, rgba: [u8; 4], width: f32, transform: Transform) {
    let mut paint = Paint { anti_alias: true, ..Paint::default() };
    paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    match kind {
        "stroke" => {
            let stroke = Stroke { width: width.max(0.0), ..Stroke::default() };
            canvas.pixmap.stroke_path(path, &paint, &stroke, transform, None);
        }
        "clear" => {
            paint.blend_mode = BlendMode::Clear;
            canvas.pixmap.fill_path(path, &paint, FillRule::Winding, transform, None);
        }
        _ => canvas.pixmap.fill_path(path, &paint, FillRule::Winding, transform, None),
    }
    canvas.revision += 1;
}
