use crate::FontId;
use rz_css::{Color, ImageLayer, Shadow};
use rz_dom::NodeId;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    pub index: u32,
    pub x: f32,
    /// Offset from the baseline.
    pub y: f32,
}

/// Where the pixels of an image come from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// An `<img>`, `<canvas>` or inline `<svg>` element.
    Node(NodeId),
    /// An element of a frame: the frame's number, then the element's.
    Framed(u32, NodeId),
    /// A CSS `url()`.
    Url(Arc<str>),
    /// The alpha channel of a CSS `url()`, filled with one colour (`mask-image`).
    Mask(Arc<str>, [u8; 4]),
}

#[derive(Debug, Clone)]
pub enum Item {
    /// Radii are top-left, top-right, bottom-right, bottom-left.
    Rect { rect: Rect, color: Color, radius: [f32; 4] },
    Border { rect: Rect, widths: [f32; 4], colors: [Color; 4], dash: [u8; 4], radius: [f32; 4] },
    Shadow { rect: Rect, shadow: Shadow, radius: f32 },
    /// Glyph positions are relative to `rect.x`; `baseline` to `rect.y`.
    Text { rect: Rect, baseline: f32, font: FontId, size: f32, color: Color, glyphs: Vec<Glyph>, text: String },
    /// Draw the image at `rect`; with `tile`, repeat tiles of that size over `area`.
    /// A linear or radial gradient filling `rect`. Points are relative to it.
    Gradient {
        rect: Rect,
        radius: [f32; 4],
        /// Start and end of a linear gradient.
        line: ((f32, f32), (f32, f32)),
        /// Centre and radii of a radial one, which replaces `line`.
        radial: Option<((f32, f32), (f32, f32))>,
        /// Offsets along the line or radius, not limited to 0..1.
        stops: Vec<(f32, Color)>,
        repeating: bool,
    },
    Image { rect: Rect, area: Rect, tile: Option<(f32, f32)>, source: Source },
    PushClip { rect: Rect, radius: [f32; 4] },
    /// Apply `[a, b, c, d]` about the centre of `rect` until the matching
    /// `PopClip`. Hit testing ignores it.
    PushTransform { rect: Rect, matrix: [f32; 4] },
    PopClip,
    /// Where an `<iframe>` shows its page; the browser fills it in.
    Frame { rect: Rect, node: NodeId },
}

impl Item {
    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Rect { rect, .. } | Item::Border { rect, .. } | Item::Shadow { rect, .. } | Item::Gradient { rect, .. } | Item::Text { rect, .. } | Item::PushClip { rect, .. } | Item::PushTransform { rect, .. } | Item::Frame { rect, .. } => {
                rect.translate(dx, dy)
            }
            Item::Image { rect, area, .. } => {
                rect.translate(dx, dy);
                area.translate(dx, dy);
            }
            Item::PopClip => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroller {
    pub node: NodeId,
    pub rect: Rect,
    /// How far it is scrolled, and how far it can be.
    pub offset: f32,
    pub max: f32,
}

/// A CSS image the page displays, which the embedder should load.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    pub url: Arc<str>,
    pub layer: ImageLayer,
}

#[derive(Default, Debug)]
pub struct DisplayList {
    pub items: Vec<Item>,
    /// Boxes and text runs in paint order, for hit testing and element geometry.
    pub boxes: Vec<(Rect, NodeId)>,
    /// Elements with more content than they show, in paint order.
    pub scrollers: Vec<Scroller>,
    pub width: f32,
    pub height: f32,
    pub background: Color,
    pub wanted: Vec<Wanted>,
}

impl DisplayList {
    /// The topmost node at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        self.boxes.iter().rev().find(|(r, _)| r.contains(x, y)).map(|b| b.1)
    }
}
