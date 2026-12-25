//! Inline formatting: words and atomic boxes, broken into lines around floats.

use crate::block::{Floats, Frame, Space};
use crate::tree::{Kind, out_of_flow};
use crate::{Cx, Edges, FontSpec, Glyph, Item, Mark, Pending, Rect, resolve_height};
use rz_css::{Float, Style, TextAlign, TextTransform, VerticalAlign, WhiteSpace};
use rz_dom::NodeId;
use std::rc::Rc;
use unicode_bidi::{BidiInfo, Level};

enum Piece {
    Word { text: String, style: Rc<Style>, dom: NodeId, width: f32, shift: f32, break_before: bool },
    Space { style: Rc<Style>, dom: NodeId, width: f32, shift: f32, wraps: bool },
    /// An inline-block, image or control; widths include margins.
    Atom { node: usize, min: f32, width: f32, shift: f32 },
    /// Start and end of an inline element, with its horizontal edges.
    Open { node: usize, width: f32 },
    Close { width: f32 },
    Float(usize),
    Positioned(usize),
    Break(Rc<Style>),
}

impl Piece {
    fn width(&self) -> f32 {
        match self {
            Piece::Word { width, .. } | Piece::Space { width, .. } | Piece::Atom { width, .. } | Piece::Open { width, .. } | Piece::Close { width } => *width,
            _ => 0.0,
        }
    }
    fn collapsible_space(&self) -> bool {
        matches!(self, Piece::Space { style, .. } if !matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap))
    }
    /// Whether the piece makes a line exist.
    fn content(&self) -> bool {
        match self {
            Piece::Word { .. } | Piece::Atom { .. } | Piece::Break(_) => true,
            Piece::Space { .. } => !self.collapsible_space(),
            Piece::Open { width, .. } | Piece::Close { width } => *width != 0.0,
            _ => false,
        }
    }
}

/// Left-to-right positions of the first `end` pieces, if the line needs
/// reordering (Unicode bidirectional algorithm, one line at a time).
fn visual_order(pieces: &[Piece], end: usize, rtl: bool) -> Option<Vec<usize>> {
    let (mut text, mut starts) = (String::new(), Vec::new());
    for (i, p) in pieces[..end].iter().enumerate() {
        let part = match p {
            Piece::Word { text, .. } => text.as_str(),
            Piece::Space { .. } => " ",
            Piece::Atom { .. } => "\u{fffc}",
            _ => continue,
        };
        starts.push((i, text.len()));
        text.push_str(part);
    }
    if !rtl && !text.chars().any(|c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fefc}' | '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')) {
        return None;
    }
    let info = BidiInfo::new(&text, Some(if rtl { Level::rtl() } else { Level::ltr() }));
    let levels: Vec<Level> = starts.iter().map(|&(_, at)| info.levels[at]).collect();
    Some(BidiInfo::reorder_visual(&levels).into_iter().map(|k| starts[k].0).collect())
}

struct Collect {
    pieces: Vec<Piece>,
    /// Containing width; `None` when measuring intrinsic sizes.
    cw: Option<f32>,
    /// Baseline shift of the enclosing inline elements, downwards.
    shift: f32,
    after_space: bool,
}

/// An inline element still open at the current position.
#[derive(Clone, Copy)]
struct Span {
    node: usize,
    x: f32,
    starts_here: bool,
}

fn ideograph(c: char) -> bool {
    matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' | '\u{F900}'..='\u{FAFF}')
}

impl Cx<'_, '_> {
    pub fn spec(&mut self, s: &Style) -> FontSpec {
        let family = self.fonts.intern(&s.families);
        FontSpec { bold: s.bold, italic: s.italic, monospace: s.monospace, serif: s.serif, family }
    }

    pub fn text_width(&mut self, s: &Style, text: &str) -> f32 {
        let spec = self.spec(s);
        self.fonts.shape(spec, text, s.font_size, s.letter_spacing, |_| {})
    }

    /// Ascent and descent of a line of `s`, including half the leading.
    fn line_extent(&mut self, s: &Style) -> (f32, f32) {
        let spec = self.spec(s);
        let (a, d) = self.fonts.line_metrics(spec, s.font_size);
        let half = (s.font_size * s.line_height - a - d) / 2.0;
        (a + half, d + half)
    }

    /// Draw `text` starting at `x` on `baseline`; returns its width.
    pub fn draw_text(&mut self, s: &Style, text: &str, x: f32, baseline: f32) -> f32 {
        let spec = self.spec(s);
        let (ascent, descent) = self.fonts.line_metrics(spec, s.font_size);
        let color = Self::faded(s, s.color);
        let mut shaped = Vec::new();
        let width = self.fonts.shape(spec, text, s.font_size, s.letter_spacing, |g| shaped.push(g));
        if !s.visible || color.a == 0 || s.font_size <= 0.0 {
            return width;
        }
        // One item per face.
        let mut rest = &shaped[..];
        while let Some(first) = rest.first() {
            let len = rest.iter().take_while(|g| g.font == first.font).count();
            let (run, tail) = rest.split_at(len);
            rest = tail;
            let (start, end) = (first.x, tail.first().map_or(width, |g| g.x));
            let rect = Rect { x: x + start, y: baseline - ascent, w: (end - start).max(0.0), h: ascent + descent };
            let glyphs = run.iter().map(|g| Glyph { index: g.glyph, x: g.x - start, y: g.y }).collect();
            let text = if tail.is_empty() && start == 0.0 { text.to_owned() } else { String::new() };
            self.emit(Item::Text { rect, baseline: ascent, font: first.font, size: s.font_size, color, glyphs, text });
        }
        if crate::BIONIC.load(std::sync::atomic::Ordering::Relaxed) {
            self.embolden(s, text, x, baseline, color);
        }
        width
    }

    /// Draw the first half of each word again, slightly to the right. This
    /// thickens it without moving anything.
    fn embolden(&mut self, s: &Style, text: &str, x: f32, baseline: f32, color: rz_css::Color) {
        let spec = self.spec(s);
        let (ascent, descent) = self.fonts.line_metrics(spec, s.font_size);
        let dx = (s.font_size * 0.045).max(0.5);
        for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            let letters = word.chars().count();
            let end = word.char_indices().nth(letters.div_ceil(2)).map_or(word.len(), |c| c.0);
            let before = word.as_ptr() as usize - text.as_ptr() as usize;
            let offset = self.fonts.shape(spec, &text[..before], s.font_size, s.letter_spacing, |_| {});
            let mut shaped = Vec::new();
            let width = self.fonts.shape(spec, &word[..end], s.font_size, s.letter_spacing, |g| shaped.push(g));
            let Some(first) = shaped.first() else { continue };
            let font = first.font;
            let rect = Rect { x: x + offset + dx, y: baseline - ascent, w: width, h: ascent + descent };
            let glyphs = shaped.iter().filter(|g| g.font == font).map(|g| Glyph { index: g.glyph, x: g.x, y: g.y }).collect();
            self.emit(Item::Text { rect, baseline: ascent, font, size: s.font_size, color, glyphs, text: String::new() });
        }
    }

    /// Draw a piece of a line with its decoration lines and hit area.
    fn text_run(&mut self, style: &Style, dom: NodeId, text: &str, x: f32, y: f32, w: f32) {
        self.draw_text(style, text, x, y);
        if style.visible && (style.underline || style.line_through) {
            let t = (style.font_size / 16.0).max(1.0);
            let color = Self::faded(style, style.color);
            for (on, at) in [(style.underline, y + t), (style.line_through, y - style.font_size * 0.3)] {
                if on {
                    self.emit(Item::Rect { rect: Rect { x, y: at, w, h: t }, color, radius: [0.0; 4] });
                }
            }
        }
        let (a, d) = self.line_extent(style);
        self.hit_box(Rect { x, y: y - a, w, h: a + d }, dom);
    }

    fn collect(&mut self, b: usize, out: &mut Collect, depth: u32) {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = n.style.clone();
        if depth > crate::tree::MAX_DEPTH {
            return;
        }
        if n.kind == Kind::Text {
            self.words(&n.text, &s, n.dom, out);
        } else if out_of_flow(&s) {
            out.pieces.push(Piece::Positioned(b));
        } else if s.float != Float::None {
            out.pieces.push(Piece::Float(b));
        } else if n.kind == Kind::Break {
            out.pieces.push(Piece::Break(s));
            out.after_space = true;
        } else if n.kind == Kind::Replaced || s.inline_level || !n.inline_level() {
            let (min, width) = match out.cw {
                Some(cw) => {
                    let w = self.used_width(b, cw, true) + Edges::of(&s, cw).margin_w();
                    (w, w)
                }
                None => self.min_max(b),
            };
            out.pieces.push(Piece::Atom { node: b, min, width, shift: out.shift });
            out.after_space = false;
        } else {
            let e = Edges::of(&s, out.cw.unwrap_or(0.0));
            let outer = out.shift;
            out.shift += match s.vertical_align {
                VerticalAlign::Sub => s.font_size * 0.2,
                VerticalAlign::Super => -s.font_size * 0.4,
                VerticalAlign::Offset(l) => -l.resolve(s.font_size * s.line_height),
                _ => 0.0,
            };
            out.pieces.push(Piece::Open { node: b, width: e.margin[3] + e.left() });
            for &c in &n.children {
                self.collect(c, out, depth + 1);
            }
            out.pieces.push(Piece::Close { width: e.margin[1] + e.border[1] + e.padding[1] });
            out.shift = outer;
        }
    }

    fn words(&mut self, text: &str, style: &Rc<Style>, dom: NodeId, out: &mut Collect) {
        let preserve = matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap);
        let keep_breaks = preserve || style.white_space == WhiteSpace::PreLine;
        let wraps = !matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::NoWrap);
        let space = self.text_width(style, " ") + style.word_spacing;
        let shift = out.shift;
        let mut word = String::new();
        let mut break_before = false;
        let mut start_of_word = true;
        macro_rules! flush {
            () => {
                if !word.is_empty() {
                    let width = self.text_width(style, &word);
                    let limit = out.cw.unwrap_or(f32::INFINITY);
                    if style.break_words && wraps && width > limit {
                        for c in std::mem::take(&mut word).chars() {
                            let text = c.to_string();
                            let width = self.text_width(style, &text);
                            out.pieces.push(Piece::Word { text, style: style.clone(), dom, width, shift, break_before: true });
                        }
                    } else {
                        let text = std::mem::take(&mut word);
                        out.pieces.push(Piece::Word { text, style: style.clone(), dom, width, shift, break_before });
                    }
                    out.after_space = false;
                }
                #[allow(unused_assignments)]
                {
                    break_before = false;
                }
            };
        }
        for c in text.chars() {
            match c {
                '\n' if keep_breaks => {
                    flush!();
                    out.pieces.push(Piece::Break(style.clone()));
                    out.after_space = true;
                    start_of_word = true;
                }
                '\t' | '\n' | '\r' | '\x0c' | ' ' => {
                    flush!();
                    start_of_word = true;
                    if preserve || !out.after_space {
                        let width = if c == '\t' && preserve { space * 8.0 } else { space };
                        out.pieces.push(Piece::Space { style: style.clone(), dom, width, shift, wraps });
                        out.after_space = true;
                    }
                }
                '\u{ad}' | '\u{200b}' => {
                    flush!();
                    break_before = wraps;
                }
                c => {
                    // Ideographs may break between any two characters.
                    if ideograph(c) {
                        flush!();
                        break_before = wraps;
                    }
                    match style.text_transform {
                        TextTransform::Uppercase => word.extend(c.to_uppercase()),
                        TextTransform::Lowercase => word.extend(c.to_lowercase()),
                        TextTransform::Capitalize if start_of_word && c.is_alphanumeric() => word.extend(c.to_uppercase()),
                        _ => word.push(c),
                    }
                    start_of_word = false;
                    if ideograph(c) {
                        flush!();
                        break_before = wraps;
                    } else if wraps && c == '-' && word.len() > 1 {
                        flush!();
                        break_before = true;
                    }
                }
            }
        }
        flush!();
    }

    fn pieces(&mut self, b: usize, cw: Option<f32>) -> Vec<Piece> {
        let nodes = self.nodes;
        let n = &nodes[b];
        let mut out = Collect { pieces: Vec::new(), cw, shift: 0.0, after_space: true };
        if n.style.display == rz_css::Display::ListItem && n.style.list_inside {
            let label = self.marker_label(b);
            if !label.is_empty() {
                let style = Rc::new(Style::text_of(&n.style));
                self.words(&format!("{label} "), &style, n.dom, &mut out);
            }
        }
        for &c in &n.children {
            self.collect(c, &mut out, 0);
        }
        out.pieces
    }

    pub fn inline_min_max(&mut self, b: usize) -> (f32, f32) {
        let pieces = self.pieces(b, None);
        let (mut min, mut max, mut chunk, mut line, mut trailing, mut floated) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for p in &pieces {
            match p {
                Piece::Break(_) => {
                    max = max.max(line - trailing);
                    (line, chunk, trailing) = (0.0, 0.0, 0.0);
                }
                Piece::Float(c) => {
                    let (a, z) = self.min_max(*c);
                    min = min.max(a);
                    floated += z;
                }
                Piece::Positioned(_) => {}
                Piece::Space { width, wraps, .. } => {
                    if line > 0.0 {
                        line += width;
                        trailing += width;
                    }
                    if *wraps {
                        chunk = 0.0;
                    } else {
                        chunk += width;
                    }
                }
                Piece::Atom { min: a, width, .. } => {
                    min = min.max(*a);
                    chunk = 0.0;
                    line += width;
                    trailing = 0.0;
                }
                Piece::Word { width, break_before, .. } => {
                    if *break_before {
                        chunk = 0.0;
                    }
                    chunk += width;
                    min = min.max(chunk);
                    line += width;
                    trailing = 0.0;
                }
                Piece::Open { width, .. } | Piece::Close { width } => {
                    chunk += width;
                    line += width;
                }
            }
        }
        // A hair of slack so content measured to fit does not wrap from rounding.
        (min.min(max.max(line - trailing + floated)) + 0.01, max.max(line - trailing + floated) + 0.01)
    }

    /// Lay out the inline content of block `b`; `h` in the result is its height.
    pub fn lines(&mut self, b: usize, content: Rect, ch: Option<f32>, floats: &mut Floats) -> Frame {
        let nodes = self.nodes;
        let block = nodes[b].style.clone();
        let doc = self.input.doc;
        let dir = std::iter::once(nodes[b].dom).chain(doc.ancestors(nodes[b].dom)).find_map(|n| doc.attr(n, "dir"));
        self.right_to_left = dir.is_some_and(|d| d.eq_ignore_ascii_case("rtl"));
        let pieces = self.pieces(b, Some(content.w));
        let strut = self.line_extent(&block);
        let strut_h = (strut.0 + strut.1).max(0.0);
        let mut result = Frame::default();
        let mut spans: Vec<Span> = Vec::new();
        let mut y = content.y;
        let mut start = 0;
        let mut first = true;
        let mut deferred: Vec<usize> = Vec::new();
        let right_edge = content.x + content.w;
        while start < pieces.len() || !deferred.is_empty() {
            for f in std::mem::take(&mut deferred) {
                self.float(f, content, y, ch, floats);
            }
            if start >= pieces.len() {
                break;
            }
            // Collapsible space at the start of a line disappears.
            if pieces[start].collapsible_space() {
                start += 1;
                continue;
            }
            let indent = if first { block.text_indent.resolve(content.w) } else { 0.0 };
            let (mut left, mut right) = floats.span(y, strut_h, content.x, right_edge);
            let mut used = indent;
            let mut end = start;
            // Where the line can be cut, if it overflows.
            let mut last_break = None;
            let mut forced = None;
            let mut has_content = false;
            let mut retry = false;
            let mut placed = Vec::new();
            while end < pieces.len() {
                let p = &pieces[end];
                match p {
                    Piece::Break(s) => {
                        forced = Some(s.clone());
                        end += 1;
                        break;
                    }
                    Piece::Float(f) => {
                        if !placed.contains(&end) {
                            let (min, _) = self.min_max(*f);
                            let width = nodes[*f].style.width.map_or(min, |w| w.resolve(content.w));
                            if used + width <= right - left + 0.5 || !has_content {
                                self.float(*f, content, y, ch, floats);
                                (left, right) = floats.span(y, strut_h, content.x, right_edge);
                            } else {
                                deferred.push(*f);
                            }
                            placed.push(end);
                        }
                        end += 1;
                        continue;
                    }
                    Piece::Space { wraps: true, .. } => last_break = Some(end),
                    Piece::Word { break_before: true, .. } | Piece::Atom { .. } if has_content => last_break = Some(end),
                    _ => {}
                }
                let w = p.width();
                if used + w > right - left + 0.5 && !matches!(p, Piece::Space { .. }) && w > 0.0 {
                    if let Some(at) = last_break.filter(|&at| at > start) {
                        end = at;
                        break;
                    }
                    // Nothing fits beside the floats: move below them.
                    if right - left < content.w - 0.5 {
                        if let Some(next) = floats.next(y) {
                            y = next;
                            retry = true;
                            break;
                        }
                    }
                }
                used += w;
                has_content |= p.content();
                // An atom may be followed by a break.
                if matches!(p, Piece::Atom { .. }) && end + 1 < pieces.len() && !matches!(pieces[end + 1], Piece::Close { .. }) {
                    last_break = Some(end + 1);
                }
                end += 1;
            }
            if retry {
                continue;
            }
            // Floats cut off with the rest of the line are placed again later.
            let line = &pieces[start..end];
            if line.iter().any(Piece::content) {
                let wrapped = forced.is_none() && end < pieces.len();
                let area = Rect { x: left + indent, y, w: (right - left - indent).max(0.0), h: 0.0 };
                let (h, baseline) = self.line(line, &block, content, area, ch, wrapped, &mut spans);
                if result.baseline.is_none() {
                    result.baseline = Some(baseline - content.y);
                }
                result.last_baseline = Some(baseline - content.y);
                y += h;
                first = false;
            } else {
                // Keep the bookkeeping of a line with nothing to show.
                for p in line {
                    match p {
                        Piece::Open { node, .. } => spans.push(Span { node: *node, x: left, starts_here: true }),
                        Piece::Close { .. } => {
                            spans.pop();
                        }
                        Piece::Positioned(c) => self.pending.push(Pending { node: *c, static_pos: (left, y), context: self.context }),
                        _ => {}
                    }
                }
            }
            start = end.max(start + 1);
        }
        result.h = y - content.y;
        result
    }

    fn atom_frame(&mut self, node: usize, x: f32, width: f32, cw: f32, ch: Option<f32>) -> (Mark, Mark, Frame, Edges) {
        let nodes = self.nodes;
        let s = nodes[node].style.clone();
        let e = Edges::of(&s, cw);
        let h = if nodes[node].kind == Kind::Replaced { None } else { resolve_height(&s, s.height, ch, e.inner_h()) };
        let space = Space { x: x + e.margin[3], y: e.margin[0], w: (width - e.margin_w()).max(0.0), h, cw, ch };
        let before = self.mark();
        let frame = self.boxed(node, space, &mut Floats::default());
        (before, self.mark(), frame, e)
    }

    fn shift_between(&mut self, from: Mark, to: Mark, dy: f32) {
        self.items[from.items..to.items].iter_mut().for_each(|i| i.value.translate(0.0, dy));
        self.boxes[from.boxes..to.boxes].iter_mut().for_each(|b| b.value.0.translate(0.0, dy));
        self.clips[from.clips..to.clips].iter_mut().for_each(|c| c.rect.translate(0.0, dy));
    }

    /// Place one line in `area`; returns its height and the baseline's y.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        pieces: &[Piece],
        block: &Style,
        content: Rect,
        area: Rect,
        ch: Option<f32>,
        wrapped: bool,
        spans: &mut Vec<Span>,
    ) -> (f32, f32) {
        let nodes = self.nodes;
        // Trailing spaces hang past the end of the line.
        let mut end = pieces.len();
        while end > 0 && (pieces[end - 1].collapsible_space() || matches!(pieces[end - 1], Piece::Float(_) | Piece::Break(_))) {
            end -= 1;
        }
        let hidden = |i: usize| i >= end && matches!(pieces[i], Piece::Space { .. });
        let width: f32 = pieces.iter().enumerate().filter(|(i, _)| !hidden(*i)).map(|(_, p)| p.width()).sum();
        let free = (area.w - width).max(0.0);
        let spaces = pieces[..end].iter().filter(|p| matches!(p, Piece::Space { .. })).count();
        let justify = block.text_align == TextAlign::Justify && wrapped && spaces > 0;
        let stretch = if justify { free / spaces as f32 } else { 0.0 };
        let rtl = self.right_to_left;
        let order = visual_order(pieces, end, rtl);
        let mut x = area.x
            + match block.text_align {
                TextAlign::Center | TextAlign::BlockCenter => free / 2.0,
                TextAlign::Right => free,
                TextAlign::Left if rtl => free,
                _ => 0.0,
            };

        // Atoms are laid out first: their baselines shape the line.
        let line_start = self.mark();
        let strut = self.line_extent(block);
        let (mut ascent, mut descent) = strut;
        // Boxes aligned to the line's top or bottom only affect its height.
        let mut tallest = 0.0f32;
        let mut atoms = Vec::new();
        let mut ax = x;
        for (i, p) in pieces.iter().enumerate() {
            match p {
                Piece::Atom { node, width, shift, .. } => {
                    let (from, to, frame, e) = self.atom_frame(*node, ax, *width, content.w, ch);
                    let s = &nodes[*node].style;
                    let outer = frame.h + e.margin_h();
                    let own = match frame.last_baseline.filter(|_| !s.overflow_hidden) {
                        Some(b) => e.margin[0] + b,
                        None => outer,
                    };
                    let above = match s.vertical_align {
                        VerticalAlign::Top | VerticalAlign::Bottom => {
                            tallest = tallest.max(outer);
                            None
                        }
                        VerticalAlign::Middle => Some(outer / 2.0 + block.font_size * 0.25),
                        VerticalAlign::TextTop => Some(strut.0),
                        VerticalAlign::TextBottom => Some(outer - strut.1),
                        VerticalAlign::Sub => Some(own - block.font_size * 0.2),
                        VerticalAlign::Super => Some(own + block.font_size * 0.4),
                        VerticalAlign::Offset(l) => Some(own + l.resolve(block.font_size * block.line_height)),
                        VerticalAlign::Baseline => Some(own),
                    };
                    let above = above.map(|a| a - shift);
                    if let Some(a) = above {
                        ascent = ascent.max(a);
                        descent = descent.max(outer - a);
                    }
                    atoms.push((from, to, above, outer, s.vertical_align));
                }
                Piece::Word { style, shift, .. } => {
                    let (a, d) = self.line_extent(style);
                    ascent = ascent.max(a - shift);
                    descent = descent.max(d + shift);
                }
                _ => {}
            }
            if !hidden(i) {
                ax += p.width() + if matches!(p, Piece::Space { .. }) { stretch } else { 0.0 };
            }
        }
        let height = (ascent + descent).max(tallest).max(0.0);
        let baseline = area.y + ascent;
        for (from, to, above, outer, align) in atoms {
            // Atoms were laid out with their margin box at y = 0.
            let top = match (above, align) {
                (Some(a), _) => baseline - a,
                (None, VerticalAlign::Bottom) => area.y + height - outer,
                _ => area.y,
            };
            self.shift_between(from, to, top);
        }
        let atom_items = self.items.split_off(line_start.items);

        // Inline element backgrounds and borders go under text and atoms.
        let mut fragments = Vec::new();
        let mut px = x;
        for (i, p) in pieces.iter().enumerate() {
            match p {
                Piece::Open { node, .. } => {
                    let e = Edges::of(&nodes[*node].style, content.w);
                    spans.push(Span { node: *node, x: px + e.margin[3], starts_here: true });
                }
                Piece::Close { width } => {
                    if let Some(span) = spans.pop() {
                        let e = Edges::of(&nodes[span.node].style, content.w);
                        fragments.push((span, px + width - e.margin[1], true));
                    }
                }
                _ => {}
            }
            if !hidden(i) {
                px += p.width() + if matches!(p, Piece::Space { .. }) { stretch } else { 0.0 };
            }
        }
        for span in spans.iter_mut() {
            fragments.push((*span, px, false));
        }
        // Outer elements have the higher box index: paint them first.
        fragments.sort_by_key(|f| std::cmp::Reverse(f.0.node));
        for (span, to, closed) in fragments {
            let n = &nodes[span.node];
            let s = &n.style;
            let e = Edges::of(s, content.w);
            let spec = self.spec(s);
            let (a, d) = self.fonts.line_metrics(spec, s.font_size);
            let rect = Rect {
                x: span.x,
                y: baseline - a - e.padding[0] - e.border[0],
                w: (to - span.x).max(0.0),
                h: a + d + e.inner_h(),
            };
            self.hit_box(rect, n.dom);
            if s.background.a > 0 || s.border_width != [0.0; 4] || s.background_image.is_some() || !s.shadows.is_empty() {
                let mut style = (**s).clone();
                if !span.starts_here {
                    style.border_width[3] = 0.0;
                }
                if !closed {
                    style.border_width[1] = 0.0;
                }
                self.decorate(&style, rect);
            }
        }
        for span in spans.iter_mut() {
            span.x = area.x;
            span.starts_here = false;
        }
        self.items.extend(atom_items);

        // Text, merging neighbours of one style into a run.
        let mut i = 0;
        if let Some(order) = order {
            // Words are drawn one by one, in the order they read on screen.
            for k in order {
                match &pieces[k] {
                    Piece::Word { text, style, dom, shift, width, .. } => {
                        self.text_run(style, *dom, text, x, baseline + shift, *width);
                        x += width;
                    }
                    p => x += p.width() + if matches!(p, Piece::Space { .. }) { stretch } else { 0.0 },
                }
            }
            for p in pieces {
                if let Piece::Positioned(c) = p {
                    self.pending.push(Pending { node: *c, static_pos: (x, area.y), context: self.context });
                }
            }
            i = pieces.len();
        }
        while i < pieces.len() {
            match &pieces[i] {
                Piece::Word { style, dom, shift, .. } | Piece::Space { style, dom, shift, .. } if !hidden(i) => {
                    let (mut text, mut w) = (String::new(), 0.0);
                    let plain = stretch == 0.0 && style.word_spacing == 0.0;
                    while i < pieces.len() && !hidden(i) {
                        match &pieces[i] {
                            Piece::Word { text: t, style: s, dom: n, width, shift: h, .. } if Rc::ptr_eq(s, style) && n == dom && h == shift => {
                                text.push_str(t);
                                w += width;
                            }
                            Piece::Space { style: s, dom: n, width, shift: h, .. } if plain && Rc::ptr_eq(s, style) && n == dom && h == shift => {
                                text.push(' ');
                                w += width;
                            }
                            _ => break,
                        }
                        i += 1;
                    }
                    if text.is_empty() {
                        // A space drawn on its own, so that it can be widened.
                        w = pieces[i].width() + stretch;
                        i += 1;
                    }
                    self.text_run(style, *dom, &text, x, baseline + shift, w);
                    x += w;
                    continue;
                }
                Piece::Positioned(c) => self.pending.push(Pending { node: *c, static_pos: (x, area.y), context: self.context }),
                p => {
                    if !hidden(i) {
                        x += p.width();
                    }
                }
            }
            i += 1;
        }
        (height, baseline)
    }
}
