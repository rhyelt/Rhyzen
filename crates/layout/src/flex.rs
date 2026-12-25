//! Flex layout.

use crate::block::{Floats, Frame, Space};
use crate::tree::{Kind, out_of_flow};
use crate::{Cx, Edges, Pending, Rect, border_size, clamp_height, clamp_width, resolve_height};
use rz_css::{Align, FlexDirection, Justify, Style};
use std::rc::Rc;

struct Flex {
    node: usize,
    style: Rc<Style>,
    e: Edges,
    base: f32,
    min: f32,
    max: f32,
    size: f32,
}

/// Offset before the first item and extra space between items.
pub(crate) fn distribute(justify: Justify, free: f32, count: usize) -> (f32, f32) {
    let n = count as f32;
    let spread = free.max(0.0);
    match justify {
        Justify::Start | Justify::Stretch => (0.0, 0.0),
        Justify::End => (free, 0.0),
        Justify::Center => (free / 2.0, 0.0),
        Justify::SpaceBetween => (0.0, if count > 1 { spread / (n - 1.0) } else { 0.0 }),
        Justify::SpaceAround => (spread / n.max(1.0) / 2.0, spread / n.max(1.0)),
        Justify::SpaceEvenly => (spread / (n + 1.0), spread / (n + 1.0)),
    }
}

/// Share `space` among items by their grow or shrink factors, within their limits.
fn resolve(items: &mut [Flex], space: f32) {
    let outer: f32 = items.iter().map(|f| f.base.clamp(f.min, f.max) + f.e.margin_w()).sum();
    let growing = outer < space;
    let mut frozen = vec![false; items.len()];
    for (f, done) in items.iter_mut().zip(&mut frozen) {
        let factor = if growing { f.style.flex_grow } else { f.style.flex_shrink };
        f.size = f.base.clamp(f.min, f.max);
        *done = factor == 0.0;
    }
    for _ in 0..=items.len() {
        let used: f32 = items.iter().zip(&frozen).map(|(f, &d)| if d { f.size } else { f.base } + f.e.margin_w()).sum();
        let free = space - used;
        let total: f32 = items
            .iter()
            .zip(&frozen)
            .filter(|x| !x.1)
            .map(|(f, _)| if growing { f.style.flex_grow } else { f.style.flex_shrink * f.base })
            .sum();
        if total <= 0.0 {
            break;
        }
        let mut violated = false;
        for (f, done) in items.iter_mut().zip(&mut frozen).filter(|x| !*x.1) {
            let share = if growing {
                free * f.style.flex_grow / total.max(1.0)
            } else {
                free * f.style.flex_shrink * f.base / total
            };
            let target = f.base + share;
            f.size = target.clamp(f.min, f.max);
            if f.size != target {
                *done = true;
                violated = true;
            }
        }
        if !violated {
            break;
        }
    }
}

impl Cx<'_, '_> {
    fn flex_items(&mut self, b: usize, origin: (f32, f32)) -> Vec<usize> {
        let nodes = self.nodes;
        let mut items = Vec::new();
        for &c in &nodes[b].children {
            if out_of_flow(&nodes[c].style) {
                self.pending.push(Pending { node: c, static_pos: origin, context: self.context });
            } else {
                items.push(c);
            }
        }
        items.sort_by_key(|&c| nodes[c].style.order);
        items
    }

    /// Height and first baseline of `b` at border-box width `w`, without keeping the result.
    pub fn measure_height(&mut self, b: usize, w: f32, cw: f32, ch: Option<f32>) -> (f32, Option<f32>) {
        let key = (b, w.to_bits(), ch.map_or(u32::MAX, f32::to_bits));
        if let Some(&v) = self.heights.get(&key) {
            return v;
        }
        let nodes = self.nodes;
        let s = nodes[b].style.clone();
        let e = Edges::of(&s, cw);
        let h = if nodes[b].kind == Kind::Replaced { None } else { resolve_height(&s, s.height, ch, e.inner_h()) };
        let mark = self.mark();
        let frame = self.boxed(b, Space { x: 0.0, y: 0.0, w, h, cw, ch }, &mut Floats::default());
        self.rollback(mark);
        self.heights.insert(key, (frame.h, frame.baseline));
        (frame.h, frame.baseline)
    }

    pub fn flex(&mut self, b: usize, content: Rect, ch: Option<f32>) -> Frame {
        let nodes = self.nodes;
        let s = nodes[b].style.clone();
        let items = self.flex_items(b, (content.x, content.y));
        let e = Edges::of(&s, content.w);
        let min_h = resolve_height(&s, s.min_height, None, e.inner_h()).map(|h| (h - e.inner_h()).max(0.0));
        if matches!(s.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse) {
            self.column(&s, items, content, ch, min_h)
        } else {
            self.row(&s, items, content, ch, min_h)
        }
    }

    fn row(&mut self, s: &Style, items: Vec<usize>, content: Rect, ch: Option<f32>, min_h: Option<f32>) -> Frame {
        let nodes = self.nodes;
        let mut flex = Vec::new();
        for node in items {
            let style = nodes[node].style.clone();
            let e = Edges::of(&style, content.w);
            let inner = e.inner_w();
            let (min_content, max_content) = self.min_max(node);
            let (min_content, max_content) = (min_content - e.margin_w(), max_content - e.margin_w());
            let specified = style.width.map(|w| border_size(&style, w, content.w, inner));
            let replaced = nodes[node].kind == Kind::Replaced;
            let base = match style.flex_basis {
                Some(l) => border_size(&style, l, content.w, inner),
                None if replaced => self.replaced_size(node, content.w, ch).0,
                None => specified.unwrap_or(max_content),
            };
            // `min-width: auto` keeps an item as wide as its content.
            let min = match style.min_width {
                Some(m) => border_size(&style, m, content.w, inner),
                None if style.overflow_hidden => inner,
                None => specified.map_or(min_content, |w| w.min(min_content)),
            };
            let max = style.max_width.map_or(f32::INFINITY, |m| border_size(&style, m, content.w, inner));
            flex.push(Flex { node, style, e, base, min: min.max(0.0), max: max.max(min.max(0.0)), size: 0.0 });
        }
        let mut lines = Vec::new();
        let (mut start, mut used) = (0, 0.0);
        for (i, f) in flex.iter().enumerate() {
            let w = f.base.clamp(f.min, f.max) + f.e.margin_w();
            if s.flex_wrap && i > start && used + s.gap + w > content.w + 0.5 {
                lines.push(start..i);
                (start, used) = (i, 0.0);
            }
            used += w + if i > start { s.gap } else { 0.0 };
        }
        if start < flex.len() {
            lines.push(start..flex.len());
        }

        let mut result = Frame::default();
        let mut y = content.y;
        let single = lines.len() == 1;
        for (li, range) in lines.into_iter().enumerate() {
            if li > 0 {
                y += s.row_gap;
            }
            let line = &mut flex[range];
            let gaps = s.gap * line.len().saturating_sub(1) as f32;
            resolve(line, content.w - gaps);
            let free = content.w - gaps - line.iter().map(|f| f.size + f.e.margin_w()).sum::<f32>();
            let autos: usize = line.iter().map(|f| usize::from(f.style.margin[1].is_none()) + usize::from(f.style.margin[3].is_none())).sum();
            let auto = if autos > 0 { free.max(0.0) / autos as f32 } else { 0.0 };
            let (lead, between) = if autos > 0 { (0.0, 0.0) } else { distribute(s.justify, free, line.len()) };

            let measured: Vec<(f32, Option<f32>)> = line.iter().map(|f| self.measure_height(f.node, f.size, content.w, ch)).collect();
            let mut cross = line.iter().zip(&measured).map(|(f, m)| m.0 + f.e.margin_h()).fold(0.0, f32::max);
            if single {
                cross = ch.unwrap_or_else(|| cross.max(min_h.unwrap_or(0.0)));
            }
            let align_of = |f: &Flex| f.style.align_self.unwrap_or(s.align);
            let shared_baseline = line
                .iter()
                .zip(&measured)
                .filter(|(f, _)| align_of(f) == Align::Baseline)
                .filter_map(|(f, m)| m.1.map(|b| b + f.e.margin[0]))
                .fold(0.0, f32::max);

            let mut x = lead;
            for (f, &(natural, baseline)) in line.iter().zip(&measured) {
                if f.style.margin[3].is_none() {
                    x += auto;
                }
                let align = align_of(f);
                let room = cross - natural - f.e.margin_h();
                let (auto_top, auto_bottom) = (f.style.margin[0].is_none(), f.style.margin[2].is_none());
                let stretched = align == Align::Stretch && f.style.height.is_none() && !auto_top && !auto_bottom && nodes[f.node].kind != Kind::Replaced;
                let dy = if auto_top || auto_bottom {
                    match (auto_top, auto_bottom) {
                        (true, true) => room.max(0.0) / 2.0,
                        (true, false) => room.max(0.0),
                        _ => 0.0,
                    }
                } else {
                    match align {
                        Align::Center => room / 2.0,
                        Align::End => room,
                        Align::Baseline => baseline.map_or(0.0, |b| (shared_baseline - b - f.e.margin[0]).max(0.0)),
                        _ => 0.0,
                    }
                };
                let height = if stretched {
                    Some(clamp_height(&f.style, cross - f.e.margin_h(), ch, f.e.inner_h()))
                } else if nodes[f.node].kind == Kind::Replaced {
                    None
                } else {
                    resolve_height(&f.style, f.style.height, ch, f.e.inner_h())
                };
                let left = x + f.e.margin[3];
                let left = if s.flex_direction == FlexDirection::RowReverse { content.w - left - f.size } else { left };
                let space = Space { x: content.x + left, y: y + f.e.margin[0] + dy, w: f.size, h: height, cw: content.w, ch };
                let frame = self.boxed(f.node, space, &mut Floats::default());
                if result.baseline.is_none() {
                    result.baseline = frame.baseline.map(|v| space.y - content.y + v);
                    result.last_baseline = result.baseline;
                }
                x += f.size + f.e.margin_w() + s.gap + between;
                if f.style.margin[1].is_none() {
                    x += auto;
                }
            }
            y += cross;
        }
        result.h = y - content.y;
        result
    }

    fn column(&mut self, s: &Style, items: Vec<usize>, content: Rect, ch: Option<f32>, min_h: Option<f32>) -> Frame {
        let nodes = self.nodes;
        let mut flex = Vec::new();
        let mut widths = Vec::new();
        for node in items {
            let style = nodes[node].style.clone();
            let e = Edges::of(&style, content.w);
            let replaced = nodes[node].kind == Kind::Replaced;
            let align = style.align_self.unwrap_or(s.align);
            let auto_sides = style.margin[1].is_none() || style.margin[3].is_none();
            let width = if align == Align::Stretch && style.width.is_none() && !auto_sides && !replaced {
                clamp_width(&style, content.w - e.margin_w(), content.w, e.inner_w())
            } else {
                self.used_width(node, content.w, true)
            };
            let natural = self.measure_height(node, width, content.w, ch).0;
            let specified = resolve_height(&style, style.height, ch, e.inner_h()).filter(|_| !replaced);
            let base = match style.flex_basis {
                // A percentage of an unknown height is `auto`.
                Some(l) if l.pct == 0.0 || ch.is_some() => border_size(&style, l, ch.unwrap_or(0.0), e.inner_h()),
                _ => specified.unwrap_or(natural),
            };
            let min = match resolve_height(&style, style.min_height, ch, e.inner_h()) {
                Some(m) => m,
                None if style.overflow_hidden => e.inner_h(),
                None => specified.map_or(natural, |h| h.min(natural)),
            };
            // Without a definite container there is nothing to flex into.
            let min = if ch.is_none() && style.flex_basis.is_some() && !style.overflow_hidden { min.max(natural) } else { min };
            let max = resolve_height(&style, style.max_height, ch, e.inner_h()).unwrap_or(f32::INFINITY);
            widths.push((width, align));
            // `resolve` works along the main axis, so put vertical margins there.
            let main = Edges { margin: [e.margin[3], e.margin[2], e.margin[1], e.margin[0]], ..e };
            flex.push(Flex { node, style, e: main, base, min: min.max(0.0), max: max.max(min.max(0.0)), size: 0.0 });
        }
        let gaps = s.row_gap * flex.len().saturating_sub(1) as f32;
        let total: f32 = flex.iter().map(|f| f.base.clamp(f.min, f.max) + f.e.margin_w()).sum::<f32>() + gaps;
        let space = ch.unwrap_or_else(|| total.max(min_h.unwrap_or(0.0)));
        resolve(&mut flex, space - gaps);
        let free = space - gaps - flex.iter().map(|f| f.size + f.e.margin_w()).sum::<f32>();
        let autos: usize = flex.iter().map(|f| usize::from(f.style.margin[0].is_none()) + usize::from(f.style.margin[2].is_none())).sum();
        let auto = if autos > 0 { free.max(0.0) / autos as f32 } else { 0.0 };
        let (lead, between) = if autos > 0 { (0.0, 0.0) } else { distribute(s.justify, free, flex.len()) };
        let mut y = lead;
        let mut result = Frame::default();
        for (f, &(width, align)) in flex.iter().zip(&widths) {
            // Back to the box's own margins.
            let e = Edges::of(&f.style, content.w);
            if f.style.margin[0].is_none() {
                y += auto;
            }
            let room = content.w - width - e.margin_w();
            let dx = match (f.style.margin[3].is_none(), f.style.margin[1].is_none()) {
                (true, true) => room.max(0.0) / 2.0,
                (true, false) => room.max(0.0),
                (false, true) => 0.0,
                _ => match align {
                    Align::Center => room / 2.0,
                    Align::End => room,
                    _ => 0.0,
                },
            };
            let top = y + e.margin[0];
            let top = if s.flex_direction == FlexDirection::ColumnReverse { space - top - f.size } else { top };
            let height = (nodes[f.node].kind != Kind::Replaced).then_some(f.size);
            let at = Space { x: content.x + e.margin[3] + dx, y: content.y + top, w: width, h: height, cw: content.w, ch };
            let frame = self.boxed(f.node, at, &mut Floats::default());
            if result.baseline.is_none() {
                result.baseline = frame.baseline.map(|v| at.y - content.y + v);
                result.last_baseline = result.baseline;
            }
            y += f.size + e.margin_h() + s.row_gap + between;
            if f.style.margin[2].is_none() {
                y += auto;
            }
        }
        result.h = space.max(if ch.is_none() { y - between - s.row_gap } else { 0.0 });
        result
    }

    pub fn flex_min_max(&mut self, b: usize) -> (f32, f32) {
        let nodes = self.nodes;
        let s = nodes[b].style.clone();
        let row = matches!(s.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
        let (mut min, mut max, mut count) = (0.0f32, 0.0f32, 0);
        for &c in &nodes[b].children {
            if out_of_flow(&nodes[c].style) {
                continue;
            }
            let (a, z) = self.min_max(c);
            count += 1;
            if row {
                min = if s.flex_wrap { min.max(a) } else { min + a };
                max += z;
            } else {
                min = min.max(a);
                max = max.max(z);
            }
        }
        if row && count > 1 {
            let gaps = s.gap * (count - 1) as f32;
            max += gaps;
            if !s.flex_wrap {
                min += gaps;
            }
        }
        (min, max)
    }
}
