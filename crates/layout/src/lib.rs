//! Rhyzen's layout engine: a box tree, laid out into a display list.
//!
//! Block formatting with floats and margin collapsing, inline formatting, flex,
//! grid, tables, positioning and stacking order.
//!
//! Not implemented: bidirectional and vertical text, complex shaping,
//! multi-column, subgrid, and transforms other than translation.

mod block;
mod display;
mod flex;
mod font;
mod gradient;
mod grid;
mod inline;
mod paint;
mod replaced;
mod table;
mod tree;

/// Bold the first half of every word (a reading aid), set by the browser.
pub static BIONIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub use display::{Scroller, DisplayList, Glyph, Item, Rect, Source, Wanted};
pub use font::{Face, FontId, FontSpec, Fonts, Shaped, WantedFont};

use rz_css::{Color, Display, Len, Style, StyleMap};
use rz_dom::{Document, NodeId};
use std::collections::HashMap;
use std::sync::Arc;
use tree::Node;

pub struct Input<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub viewport: (f32, f32),
    /// Natural sizes of decoded images, keyed by element.
    pub images: &'a HashMap<NodeId, (f32, f32)>,
    /// Natural sizes of decoded CSS images, keyed by URL.
    pub urls: &'a HashMap<Arc<str>, (f32, f32)>,
    /// How far each scrollable element is scrolled.
    pub scrolls: &'a HashMap<NodeId, f32>,
}

pub fn layout(input: &Input, fonts: &mut Fonts) -> DisplayList {
    let (nodes, root) = tree::build(input.doc, input.styles);
    let mut cx = Cx::new(input, &nodes, fonts);
    let (vw, vh) = input.viewport;
    let mut background = Color::rgb(255, 255, 255);
    let mut height = 0.0;
    if let Some(root) = root {
        // The canvas takes the root's background, or else the body's.
        let body = nodes[root].children.iter().copied().find(|&c| input.doc.tag(nodes[c].dom) == Some("body"));
        if let Some(c) = [Some(root), body].into_iter().flatten().map(|b| nodes[b].style.background).find(|c| c.a > 0) {
            background = c;
        }
        height = cx.root(root, vw, vh);
    }
    cx.finish(vw, height, background)
}

/// Resolved margins, borders and padding.
#[derive(Clone, Copy, Default)]
pub(crate) struct Edges {
    pub margin: [f32; 4],
    pub border: [f32; 4],
    pub padding: [f32; 4],
}

impl Edges {
    /// `base` is the containing block's width.
    pub fn of(s: &Style, base: f32) -> Edges {
        let internal = matches!(s.display, Display::TableRow | Display::TableRowGroup);
        Edges {
            margin: if internal || s.display == Display::TableCell { [0.0; 4] } else { s.margin.map(|m| m.map_or(0.0, |m| m.resolve(base))) },
            border: if internal { [0.0; 4] } else { s.border_width },
            padding: if internal { [0.0; 4] } else { s.padding.map(|p| p.resolve(base).max(0.0)) },
        }
    }
    pub fn left(&self) -> f32 {
        self.border[3] + self.padding[3]
    }
    pub fn top(&self) -> f32 {
        self.border[0] + self.padding[0]
    }
    pub fn inner_w(&self) -> f32 {
        self.border[1] + self.border[3] + self.padding[1] + self.padding[3]
    }
    pub fn inner_h(&self) -> f32 {
        self.border[0] + self.border[2] + self.padding[0] + self.padding[2]
    }
    pub fn margin_w(&self) -> f32 {
        self.margin[1] + self.margin[3]
    }
    pub fn margin_h(&self) -> f32 {
        self.margin[0] + self.margin[2]
    }
}

/// A `width`/`height` value as a border-box size.
pub(crate) fn border_size(s: &Style, value: Len, base: f32, inner: f32) -> f32 {
    let v = value.resolve(base);
    if s.border_box { v.max(inner) } else { v.max(0.0) + inner }
}

/// Apply `min-width`/`max-width` to a border-box width.
pub(crate) fn clamp_width(s: &Style, mut w: f32, base: f32, inner: f32) -> f32 {
    if let Some(max) = s.max_width {
        w = w.min(border_size(s, max, base, inner));
    }
    if let Some(min) = s.min_width {
        w = w.max(border_size(s, min, base, inner));
    }
    w.max(0.0)
}

/// A height value, if it can be resolved: percentages need a definite containing height.
pub(crate) fn resolve_height(s: &Style, value: Option<Len>, cb: Option<f32>, inner: f32) -> Option<f32> {
    let v = value?;
    if v.pct != 0.0 && cb.is_none() {
        return None;
    }
    Some(border_size(s, v, cb.unwrap_or(0.0), inner))
}

pub(crate) fn clamp_height(s: &Style, mut h: f32, cb: Option<f32>, inner: f32) -> f32 {
    if let Some(max) = resolve_height(s, s.max_height, cb, inner) {
        h = h.min(max);
    }
    if let Some(min) = resolve_height(s, s.min_height, cb, inner) {
        h = h.max(min);
    }
    h.max(0.0)
}

/// Position in a stacking order: (z-index, sequence) per level.
pub(crate) type Layer = Vec<(i32, u32)>;

pub(crate) struct Clip {
    pub rect: Rect,
    pub radius: [f32; 4],
    pub parent: u32,
    /// Not a clip: transform what is inside about the centre of `rect`.
    pub matrix: Option<[f32; 4]>,
}

pub(crate) struct Entry<T> {
    pub value: T,
    pub layer: u32,
    pub clip: u32,
}

/// An out-of-flow box waiting for its containing block.
pub(crate) struct Pending {
    pub node: usize,
    pub static_pos: (f32, f32),
    /// Stacking context it was found in.
    pub context: u32,
}

/// A point to move or roll back to.
#[derive(Clone, Copy)]
pub(crate) struct Mark {
    pub items: usize,
    pub boxes: usize,
    pub clips: usize,
    pub pending: usize,
}

pub(crate) struct Cx<'a, 'f> {
    /// (node, offset, maximum), completed with a rectangle at the end.
    pub scrollers: Vec<(NodeId, f32, f32)>,
    /// Base direction of the block whose lines are being set.
    pub right_to_left: bool,
    pub input: &'a Input<'a>,
    pub nodes: &'a [Node],
    pub fonts: &'f mut Fonts,
    pub items: Vec<Entry<Item>>,
    pub boxes: Vec<Entry<(Rect, NodeId)>>,
    pub clips: Vec<Clip>,
    pub layers: Vec<Layer>,
    pub layer: u32,
    /// Layer of the nearest stacking context.
    pub context: u32,
    pub clip: u32,
    pub sequence: u32,
    pub pending: Vec<Pending>,
    pub wanted: Vec<Wanted>,
    pub depth: u32,
    pub intrinsic: HashMap<usize, (f32, f32)>,
    /// Measured (height, baseline) by box, width and containing height.
    pub heights: HashMap<(usize, u32, u32), (f32, Option<f32>)>,
}

impl<'a, 'f> Cx<'a, 'f> {
    fn new(input: &'a Input<'a>, nodes: &'a [Node], fonts: &'f mut Fonts) -> Self {
        Cx {
            scrollers: Vec::new(),
            right_to_left: false,
            input,
            nodes,
            fonts,
            items: Vec::new(),
            boxes: Vec::new(),
            clips: vec![Clip { rect: Rect::default(), radius: [0.0; 4], parent: 0, matrix: None }],
            layers: vec![Vec::new()],
            layer: 0,
            context: 0,
            clip: 0,
            sequence: 0,
            pending: Vec::new(),
            wanted: Vec::new(),
            depth: 0,
            intrinsic: HashMap::new(),
            heights: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests;
