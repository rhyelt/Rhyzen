//! Block formatting: box sizing, margin collapsing, floats and positioning.

use crate::tree::{Kind, MAX_DEPTH, Node, out_of_flow};
use crate::{Cx, Edges, Item, Mark, Pending, Rect, border_size, clamp_height, clamp_width, resolve_height};
use rz_css::{Color, Clear, Display, Float, Position, Style, TextAlign};

/// Vertical margins that collapse together.
#[derive(Clone, Copy, Default)]
pub(crate) struct Margin {
    positive: f32,
    negative: f32,
}

impl Margin {
    pub fn of(v: f32) -> Margin {
        Margin { positive: v.max(0.0), negative: v.min(0.0) }
    }
    pub fn join(self, o: Margin) -> Margin {
        Margin { positive: self.positive.max(o.positive), negative: self.negative.min(o.negative) }
    }
    pub fn sum(self) -> f32 {
        self.positive + self.negative
    }
}

/// The floats of one block formatting context (margin boxes).
#[derive(Default)]
pub(crate) struct Floats {
    list: Vec<(Rect, bool)>,
}

impl Floats {
    /// Left and right limits for content occupying `y..y+h` of `left..right`.
    pub fn span(&self, y: f32, h: f32, mut left: f32, mut right: f32) -> (f32, f32) {
        for &(r, is_left) in &self.list {
            if r.y < y + h.max(1.0) && r.y + r.h > y {
                if is_left {
                    left = left.max(r.x + r.w);
                } else {
                    right = right.min(r.x);
                }
            }
        }
        (left, right)
    }

    /// The next y below `y` where the available width changes.
    pub fn next(&self, y: f32) -> Option<f32> {
        self.list.iter().map(|(r, _)| r.y + r.h).filter(|&b| b > y).reduce(f32::min)
    }

    /// The first y at or after `y` where `w` fits.
    pub fn fit(&self, mut y: f32, w: f32, h: f32, left: f32, right: f32) -> f32 {
        loop {
            let (l, r) = self.span(y, h, left, right);
            if r - l >= w - 0.01 {
                return y;
            }
            match self.next(y) {
                Some(n) => y = n,
                None => return y,
            }
        }
    }

    pub fn clear(&self, clear: Clear, y: f32) -> f32 {
        let applies = |left: bool| match clear {
            Clear::None => false,
            Clear::Left => left,
            Clear::Right => !left,
            Clear::Both => true,
        };
        self.list.iter().filter(|f| applies(f.1)).map(|(r, _)| r.y + r.h).fold(y, f32::max)
    }

    pub fn bottom(&self) -> Option<f32> {
        self.list.iter().map(|(r, _)| r.y + r.h).reduce(f32::max)
    }
}

/// What laying out a box produced.
#[derive(Clone, Copy, Default)]
pub(crate) struct Frame {
    pub h: f32,
    /// Distance from the top of the border box to the first and last text baselines.
    pub baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    /// The box's own entry in `boxes`, and its own background and border items.
    pub hit: usize,
    pub deco: (usize, usize),
}

/// A border box to lay out.
#[derive(Clone, Copy)]
pub(crate) struct Space {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    /// Forced border-box height.
    pub h: Option<f32>,
    /// Containing block size.
    pub cw: f32,
    pub ch: Option<f32>,
}

/// Whether a box starts its own block formatting context.
fn establishes_context(n: &Node) -> bool {
    let s = &n.style;
    n.kind == Kind::Replaced
        || n.item
        || s.float != Float::None
        || s.inline_level
        || s.overflow_hidden
        || out_of_flow(s)
        || matches!(s.display, Display::FlowRoot | Display::Flex | Display::Grid | Display::Table | Display::TableCell | Display::TableCaption)
}

impl Cx<'_, '_> {
    /// Lay out the document; returns its height.
    pub fn root(&mut self, root: usize, vw: f32, vh: f32) -> f32 {
        let s = self.nodes[root].style.clone();
        let e = Edges::of(&s, vw);
        let w = self.used_width(root, vw, false);
        let top = self.margin_top(root, vw).sum();
        let mut floats = Floats::default();
        let space = Space { x: e.margin[3], y: top, w, h: resolve_height(&s, s.height, Some(vh), e.inner_h()), cw: vw, ch: Some(vh) };
        let frame = self.boxed(root, space, &mut floats);
        self.place_pending(0, Rect { x: 0.0, y: 0.0, w: vw, h: vh }, true);
        top + frame.h + e.margin[2]
    }

    /// The border-box width of `b` in a containing block `cw` wide.
    pub fn used_width(&mut self, b: usize, cw: f32, shrink: bool) -> f32 {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = &n.style;
        let e = Edges::of(s, cw);
        let inner = e.inner_w();
        if n.kind == Kind::Replaced {
            return self.replaced_size(b, cw, None).0;
        }
        if let Some(width) = s.width {
            let mut w = border_size(s, width, cw, inner);
            if s.display == Display::Table {
                w = w.max(self.min_max(b).0 - e.margin_w());
            }
            return clamp_width(s, w, cw, inner);
        }
        let available = (cw - e.margin_w()).max(0.0);
        let button = self.input.doc.tag(n.dom) == Some("button") && !n.anonymous;
        let shrink = shrink || button || s.float != Float::None || s.inline_level || out_of_flow(s) || s.display == Display::Table;
        let w = if shrink {
            let (min, max) = self.min_max(b);
            (max - e.margin_w()).min(available).max(min - e.margin_w())
        } else {
            available
        };
        clamp_width(s, w, cw, inner)
    }

    /// The top margin of `b`, including those of first children that collapse through it.
    pub fn margin_top(&self, b: usize, cw: f32) -> Margin {
        self.collapsed(b, cw, 0, 0)
    }

    fn margin_bottom(&self, b: usize, cw: f32) -> Margin {
        self.collapsed(b, cw, 2, 0)
    }

    fn collapsed(&self, b: usize, cw: f32, side: usize, depth: u32) -> Margin {
        let n = &self.nodes[b];
        let e = Edges::of(&n.style, cw);
        let mut m = Margin::of(e.margin[side]);
        let open = e.border[side] == 0.0 && e.padding[side] == 0.0 && (side == 0 || n.style.height.is_none() && n.style.min_height.is_none());
        if depth < 32 && open && !establishes_context(n) && self.passes_margins(b) {
            let in_flow = |c: &usize| !self.nodes[*c].floating();
            let found = if side == 0 { n.children.iter().copied().find(in_flow) } else { n.children.iter().copied().rev().find(in_flow) };
            if let Some(c) = found {
                let cn = &self.nodes[c];
                if !cn.inline_level() && cn.style.clear == Clear::None {
                    m = m.join(self.collapsed(c, cw, side, depth + 1));
                }
            }
        }
        m
    }

    /// Whether this is a block container whose children's margins can pass through.
    fn passes_margins(&self, b: usize) -> bool {
        matches!(self.nodes[b].style.display, Display::Block | Display::ListItem) && self.input.doc.tag(self.nodes[b].dom) != Some("html")
    }

    /// Lay out the border box of `b` at `space`, with everything inside it.
    pub fn boxed(&mut self, b: usize, space: Space, floats: &mut Floats) -> Frame {
        if self.depth >= MAX_DEPTH {
            return Frame::default();
        }
        self.depth += 1;
        let frame = self.boxed_inner(b, space, floats);
        self.depth -= 1;
        frame
    }

    fn boxed_inner(&mut self, b: usize, space: Space, floats: &mut Floats) -> Frame {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = n.style.clone();
        let e = Edges::of(&s, space.cw);
        let inner_w = (space.w - e.inner_w()).max(0.0);
        let positioned = s.position != Position::Static && !n.anonymous;
        let layered = positioned || s.z_index.is_some() && !n.anonymous;
        let layer = layered.then(|| self.push_layer(s.z_index));
        let start = self.mark();
        let hit = self.hit_box(Rect::default(), n.dom);
        let turned = !n.anonymous && (s.rotate != 0.0 || s.scale != (1.0, 1.0));
        let turn = turned.then(|| {
            let (sin, cos) = s.rotate.sin_cos();
            let outer = self.push_transform([cos * s.scale.0, sin * s.scale.0, -sin * s.scale.1, cos * s.scale.1]);
            (outer, self.clip as usize)
        });
        // The height children resolve percentages against.
        let definite = space.h.or_else(|| resolve_height(&s, s.height, space.ch, e.inner_h()));
        let definite = definite.map(|h| clamp_height(&s, h, space.ch, e.inner_h()));
        let content = Rect {
            x: space.x + e.left(),
            y: space.y + e.top(),
            w: inner_w,
            h: definite.map_or(0.0, |h| (h - e.inner_h()).max(0.0)),
        };
        let content_h_known = definite.map(|_| content.h);
        let deco_start = self.items.len();

        let mut own = Floats::default();
        let context = establishes_context(n) || self.input.doc.tag(n.dom) == Some("html") && !n.anonymous;
        let previous_clip = self.clip;
        let clipping = s.overflow_hidden && n.kind != Kind::Replaced && !matches!(self.input.doc.tag(n.dom), Some("html" | "body"));
        if clipping {
            // The clip rectangle is filled in once the height is known.
            self.push_clip(Rect::default(), [0.0; 4]);
        }
        let clip_index = self.clip as usize;

        let mut result = match (n.kind == Kind::Replaced, s.display) {
            (true, _) => Frame::default(),
            (_, Display::Flex) => self.flex(b, content, content_h_known),
            (_, Display::Grid) => self.grid(b, content, content_h_known),
            (_, Display::Table) => self.table(b, content, content_h_known),
            _ => {
                let floats = if context { &mut own } else { &mut *floats };
                let mut f = self.flow(b, content, content_h_known, floats);
                if let Some(bottom) = own.bottom() {
                    f.h = f.h.max(bottom - content.y);
                }
                f
            }
        };
        let auto_h = result.h + e.inner_h();
        let h = if n.kind == Kind::Replaced {
            space.h.unwrap_or_else(|| self.replaced_size(b, space.cw, space.ch).1)
        } else {
            let h = definite.unwrap_or_else(|| clamp_height(&s, auto_h, space.ch, e.inner_h()));
            // Tables grow to hold their rows.
            if s.display == Display::Table { h.max(auto_h) } else { h }
        };
        let h = h.max(0.0);
        let rect = Rect { x: space.x, y: space.y, w: space.w, h };
        if clipping {
            let radius = Cx::radius(&s, rect);
            let clip = &mut self.clips[clip_index];
            clip.rect = Rect {
                x: space.x + e.border[3],
                y: space.y + e.border[0],
                w: (space.w - e.border[1] - e.border[3]).max(0.0),
                h: (h - e.border[0] - e.border[2]).max(0.0),
            };
            clip.radius = radius;
        }
        if let Some((_, index)) = turn {
            self.clips[index].rect = rect;
        }
        if clipping && s.scrolls && !n.anonymous && auto_h > h + 1.0 {
            let max = auto_h - h;
            let offset = self.input.scrolls.get(&n.dom).copied().unwrap_or(0.0).clamp(0.0, max);
            if offset > 0.0 {
                self.items[deco_start..].iter_mut().for_each(|i| i.value.translate(0.0, -offset));
                self.boxes[hit + 1..].iter_mut().for_each(|b| b.value.0.translate(0.0, -offset));
                // The first clip after `start` is this box's own.
                self.clips[clip_index + 1..].iter_mut().for_each(|c| c.rect.translate(0.0, -offset));
            }
            self.scrollers.push((n.dom, offset, max));
            // A thumb showing the position.
            let track = h - e.border[0] - e.border[2];
            let thumb = (track * track / (track + max)).max(20.0).min(track);
            let at = space.y + e.border[0] + (track - thumb) * offset / max;
            let bar = Rect { x: space.x + space.w - e.border[1] - 6.0, y: at, w: 4.0, h: thumb };
            // A few pixels of overflow, or a very short box, is nearly always
            // a layout detail rather than something to scroll.
            if h >= 60.0 && max >= 8.0 {
                self.emit(Item::Rect { rect: bar, color: Color { r: 128, g: 128, b: 128, a: 150 }, radius: [2.0; 4] });
            }
        }
        self.clip = previous_clip;
        if !n.anonymous {
            self.boxes[hit].value.0 = rect;
        }

        // Background and border go under the content.
        let content_items = self.items.split_off(deco_start);
        if !n.anonymous {
            self.decorate(&s, rect);
        }
        let deco = (deco_start, self.items.len());
        self.items.extend(content_items);

        let visible = s.visible && s.opacity > 0.0;
        if n.kind == Kind::Replaced && visible {
            let inner = Rect { x: content.x, y: content.y, w: inner_w, h: (h - e.inner_h()).max(0.0) };
            self.replaced(b, inner);
            result.baseline = self.replaced_baseline(b, inner).map(|y| y - space.y);
            result.last_baseline = result.baseline;
        }
        if s.display == Display::ListItem && !s.list_inside && visible {
            let baseline = result.baseline.map(|v| space.y + v);
            self.marker(b, content.x, baseline, content.y);
        }

        if let Some((outer, _)) = turn {
            self.clip = outer;
        }

        if positioned {
            let padding_box = Rect {
                x: space.x + e.border[3],
                y: space.y + e.border[0],
                w: (space.w - e.border[1] - e.border[3]).max(0.0),
                h: (h - e.border[0] - e.border[2]).max(0.0),
            };
            self.place_pending(start.pending, padding_box, false);
        }
        if s.position == Position::Relative {
            let dx = s.inset[3].map(|l| l.resolve(space.cw)).or_else(|| s.inset[1].map(|r| -r.resolve(space.cw))).unwrap_or(0.0);
            let base = space.ch.unwrap_or(0.0);
            let dy = s.inset[0].map(|t| t.resolve(base)).or_else(|| s.inset[2].map(|b| -b.resolve(base))).unwrap_or(0.0);
            self.shift(start, dx, dy);
        }
        if s.translate != Default::default() && !n.anonymous {
            self.shift(start, s.translate.0.resolve(space.w), s.translate.1.resolve(h));
        }
        if let Some(previous) = layer {
            self.pop_layer(previous);
        }
        Frame { h, hit, deco, ..result }
    }

    /// Stretch a laid-out box to height `h`, moving its content down by `dy`.
    pub fn stretch(&mut self, frame: Frame, start: Mark, h: f32, dy: f32) {
        if let Some(b) = self.boxes.get_mut(frame.hit) {
            if b.value.0.w > 0.0 {
                b.value.0.h = h;
            }
        }
        for i in frame.deco.0..frame.deco.1 {
            match &mut self.items[i].value {
                Item::Rect { rect, .. } | Item::Border { rect, .. } | Item::Shadow { rect, .. } => rect.h = h,
                Item::Image { area, .. } => area.h = area.h.max(h),
                _ => {}
            }
        }
        if dy != 0.0 {
            // Move everything but the box's own decorations.
            self.items[frame.deco.1..].iter_mut().for_each(|i| i.value.translate(0.0, dy));
            self.boxes[frame.hit + 1..].iter_mut().for_each(|b| b.value.0.translate(0.0, dy));
            self.clips[start.clips..].iter_mut().for_each(|c| c.rect.translate(0.0, dy));
        }
    }

    /// Normal flow of a block container; `h` in the result is the content height.
    pub fn flow(&mut self, b: usize, content: Rect, ch: Option<f32>, floats: &mut Floats) -> Frame {
        let nodes = self.nodes;
        let n = &nodes[b];
        if n.children.iter().all(|&c| nodes[c].inline_level() || nodes[c].floating()) {
            return self.lines(b, content, ch, floats);
        }
        let parent_s = n.style.clone();
        let e = Edges::of(&parent_s, content.w);
        let passes = !establishes_context(n) && self.passes_margins(b);
        let top_open = passes && e.border[0] == 0.0 && e.padding[0] == 0.0;
        let bottom_open = passes && e.border[2] == 0.0 && e.padding[2] == 0.0 && parent_s.height.is_none() && parent_s.min_height.is_none();
        let mut y = content.y;
        let mut pending = Margin::default();
        // Until something occupies space, top margins belong to the parent.
        let mut at_top = top_open;
        let mut result = Frame::default();
        for &c in &n.children {
            let s = nodes[c].style.clone();
            if out_of_flow(&s) {
                self.pending.push(Pending { node: c, static_pos: (content.x, y + pending.sum()), context: self.context });
                continue;
            }
            if s.float != Float::None {
                self.float(c, content, y + pending.sum(), ch, floats);
                continue;
            }
            let ce = Edges::of(&s, content.w);
            let top = self.margin_top(c, content.w);
            let mut by = if at_top { y } else { y + pending.join(top).sum() };
            let cleared = floats.clear(s.clear, by);
            if cleared > by {
                by = cleared;
                at_top = false;
            }
            // Boxes with their own formatting context sit beside floats.
            let (mut x, mut cw) = (content.x, content.w);
            let own_context = establishes_context(&nodes[c]);
            if own_context {
                let needed = match s.width {
                    Some(w) => w.resolve(content.w),
                    None => self.min_max(c).0,
                };
                by = floats.fit(by, needed.min(content.w), 1.0, content.x, content.x + content.w);
                let (l, r) = floats.span(by, 1.0, content.x, content.x + content.w);
                (x, cw) = (l, (r - l).max(0.0));
            }
            let w = self.used_width(c, cw, false);
            let free = cw - w - ce.margin_w();
            let mut left = ce.margin[3];
            if free > 0.0 {
                left = match (s.margin[3].is_none(), s.margin[1].is_none()) {
                    (true, true) => free / 2.0,
                    (true, false) => free,
                    (false, false) if parent_s.text_align == TextAlign::BlockCenter => left + free / 2.0,
                    _ => left,
                };
            }
            let space = Space {
                x: x + left,
                y: by,
                w,
                h: if nodes[c].kind == Kind::Replaced { None } else { resolve_height(&s, s.height, ch, ce.inner_h()) },
                cw: content.w,
                ch,
            };
            let frame = self.boxed(c, space, floats);
            let bottom = self.margin_bottom(c, content.w);
            if result.baseline.is_none() {
                result.baseline = frame.baseline.map(|v| by - content.y + v);
            }
            result.last_baseline = frame.last_baseline.map(|v| by - content.y + v).or(result.last_baseline);
            if frame.h <= 0.0 && !own_context && s.clear == Clear::None {
                // An empty box's margins collapse through it.
                pending = pending.join(top).join(bottom);
                continue;
            }
            y = by + frame.h;
            pending = bottom;
            at_top = false;
        }
        if !bottom_open {
            y += pending.sum();
        }
        result.h = (y - content.y).max(0.0);
        result
    }

    /// Lay out a float and place it at or below `y`.
    pub fn float(&mut self, c: usize, content: Rect, y: f32, ch: Option<f32>, floats: &mut Floats) {
        let nodes = self.nodes;
        let s = nodes[c].style.clone();
        let e = Edges::of(&s, content.w);
        let w = self.used_width(c, content.w, true);
        let start = self.mark();
        let space = Space { x: 0.0, y: 0.0, w, h: None, cw: content.w, ch };
        let layer = self.push_layer(None);
        let frame = self.boxed(c, space, &mut Floats::default());
        self.pop_layer(layer);
        let (outer_w, outer_h) = (w + e.margin_w(), frame.h + e.margin_h());
        let left = s.float == Float::Left;
        let (l, r) = (content.x, content.x + content.w);
        // A float is never above one that came before it.
        let top = floats.list.iter().map(|f| f.0.y).fold(floats.clear(s.clear, y), f32::max);
        let at = floats.fit(top, outer_w, outer_h, l, r);
        let (sl, sr) = floats.span(at, outer_h, l, r);
        let x = if left { sl } else { sr - outer_w };
        self.shift(start, x + e.margin[3], at + e.margin[0]);
        floats.list.push((Rect { x, y: at, w: outer_w, h: outer_h }, left));
    }

    /// Lay out the out-of-flow boxes found since `from` against containing block `cb`.
    /// Fixed boxes wait for the root pass, where `all` is set.
    pub fn place_pending(&mut self, from: usize, cb: Rect, all: bool) {
        let mut i = from;
        let mut guard = 0;
        while i < self.pending.len() && guard < 20_000 {
            guard += 1;
            let fixed = self.nodes[self.pending[i].node].style.position == Position::Fixed;
            if fixed && !all {
                i += 1;
                continue;
            }
            let p = self.pending.remove(i);
            let cb = if fixed { Rect { x: 0.0, y: 0.0, w: self.input.viewport.0, h: self.input.viewport.1 } } else { cb };
            self.absolute(p, cb);
        }
    }

    fn absolute(&mut self, p: Pending, cb: Rect) {
        let nodes = self.nodes;
        let s: std::rc::Rc<Style> = nodes[p.node].style.clone();
        let e = Edges::of(&s, cb.w);
        let left = s.inset[3].map(|l| l.resolve(cb.w));
        let right = s.inset[1].map(|l| l.resolve(cb.w));
        let top = s.inset[0].map(|l| l.resolve(cb.h));
        let bottom = s.inset[2].map(|l| l.resolve(cb.h));
        let available = (cb.w - left.unwrap_or(0.0) - right.unwrap_or(0.0)).max(0.0);
        let replaced = nodes[p.node].kind == Kind::Replaced;
        let w = match (s.width, left, right) {
            (None, Some(_), Some(_)) if !replaced => clamp_width(&s, (available - e.margin_w()).max(0.0), cb.w, e.inner_w()),
            _ => self.used_width(p.node, available, true),
        };
        let h = match (s.height, top, bottom) {
            _ if replaced => None,
            (Some(_), ..) => resolve_height(&s, s.height, Some(cb.h), e.inner_h()),
            (None, Some(t), Some(b)) => Some(clamp_height(&s, cb.h - t - b - e.margin_h(), Some(cb.h), e.inner_h())),
            _ => None,
        };
        // Auto margins centre a box pinned on both sides.
        let centred = if left.is_some() && right.is_some() && s.margin[3].is_none() && s.margin[1].is_none() {
            ((available - w) / 2.0).max(0.0)
        } else {
            0.0
        };
        let x = match (left, right) {
            (Some(l), _) => cb.x + l + e.margin[3] + centred,
            (None, Some(r)) => cb.x + cb.w - r - w - e.margin[1],
            _ => p.static_pos.0 + e.margin[3],
        };
        let y = top.map_or(p.static_pos.1, |t| cb.y + t) + e.margin[0];
        let previous = (self.layer, self.context, self.clip);
        (self.layer, self.context, self.clip) = (p.context, p.context, 0);
        let start = self.mark();
        let space = Space { x, y, w, h, cw: cb.w, ch: Some(cb.h) };
        let frame = self.boxed(p.node, space, &mut Floats::default());
        match (top, bottom, h) {
            (None, Some(b), _) => self.shift(start, 0.0, cb.y + cb.h - b - e.margin[2] - frame.h - y),
            (Some(t), Some(b), Some(h)) if s.margin[0].is_none() && s.margin[2].is_none() => {
                self.shift(start, 0.0, ((cb.h - t - b - h) / 2.0).max(0.0));
            }
            _ => {}
        }
        (self.layer, self.context, self.clip) = previous;
    }

    /// (min-content, max-content) width of the margin box of `b`.
    pub fn min_max(&mut self, b: usize) -> (f32, f32) {
        if let Some(&v) = self.intrinsic.get(&b) {
            return v;
        }
        if self.depth >= MAX_DEPTH {
            return (0.0, 0.0);
        }
        self.depth += 1;
        let v = self.measure(b);
        self.depth -= 1;
        self.intrinsic.insert(b, v);
        v
    }

    fn measure(&mut self, b: usize) -> (f32, f32) {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = &n.style;
        let e = Edges::of(s, 0.0);
        let inner = e.inner_w();
        let margins = e.margin_w();
        if n.kind == Kind::Replaced {
            let w = self.replaced_size(b, 0.0, None).0;
            // A percentage width can shrink to nothing.
            let elastic = s.width.is_some_and(|w| w.pct != 0.0) || s.max_width.is_some_and(|w| w.pct != 0.0);
            return (if elastic { 0.0 } else { w } + margins, w + margins);
        }
        if let Some(w) = s.width.filter(|w| w.pct == 0.0 && !matches!(s.display, Display::Table | Display::TableCell)) {
            let w = clamp_width(s, border_size(s, w, 0.0, inner), 0.0, inner) + margins;
            return (w, w);
        }
        let (min, max) = match s.display {
            Display::Flex => self.flex_min_max(b),
            Display::Grid => self.grid_min_max(b),
            Display::Table => self.table_min_max(b),
            _ => self.block_min_max(b),
        };
        let limit = |v: f32| {
            let mut v = v + inner;
            if let Some(max) = s.max_width.filter(|w| w.pct == 0.0) {
                v = v.min(border_size(s, max, 0.0, inner));
            }
            if let Some(min) = s.min_width.filter(|w| w.pct == 0.0) {
                v = v.max(border_size(s, min, 0.0, inner));
            }
            v + margins
        };
        (limit(min), limit(max))
    }

    fn block_min_max(&mut self, b: usize) -> (f32, f32) {
        let nodes = self.nodes;
        let children = &nodes[b].children;
        if children.iter().all(|&c| nodes[c].inline_level() || nodes[c].floating()) {
            return self.inline_min_max(b);
        }
        let (mut min, mut max, mut floated) = (0.0f32, 0.0f32, 0.0f32);
        for &c in children {
            if out_of_flow(&nodes[c].style) {
                continue;
            }
            let (a, z) = self.min_max(c);
            min = min.max(a);
            if nodes[c].style.float == Float::None {
                max = max.max(z).max(floated);
                floated = 0.0;
            } else {
                floated += z;
            }
        }
        (min, max.max(floated))
    }
}
