//! Emitting display items, moving them, and putting them in stacking order.

use crate::{Clip, Cx, DisplayList, Entry, Item, Mark, Rect, Source, Wanted};
use crate::display::Scroller;
use rz_css::{Color, ImageLayer, Len, Shadow, Style};
use rz_dom::NodeId;

impl Cx<'_, '_> {
    pub fn mark(&self) -> Mark {
        Mark { items: self.items.len(), boxes: self.boxes.len(), clips: self.clips.len(), pending: self.pending.len() }
    }

    /// Move everything produced since `mark`.
    pub fn shift(&mut self, mark: Mark, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.items[mark.items..].iter_mut().for_each(|i| i.value.translate(dx, dy));
        self.boxes[mark.boxes..].iter_mut().for_each(|b| b.value.0.translate(dx, dy));
        self.clips[mark.clips..].iter_mut().for_each(|c| c.rect.translate(dx, dy));
        let from = mark.pending.min(self.pending.len());
        for p in &mut self.pending[from..] {
            p.static_pos.0 += dx;
            p.static_pos.1 += dy;
        }
    }

    /// Discard everything produced since `mark`.
    pub fn rollback(&mut self, mark: Mark) {
        self.items.truncate(mark.items);
        self.boxes.truncate(mark.boxes);
        self.clips.truncate(mark.clips);
        self.pending.truncate(mark.pending);
    }

    pub fn emit(&mut self, item: Item) {
        let (layer, clip) = (self.layer, self.clip);
        self.items.push(Entry { value: item, layer, clip });
    }

    pub fn hit_box(&mut self, rect: Rect, node: NodeId) -> usize {
        let (layer, clip) = (self.layer, self.clip);
        self.boxes.push(Entry { value: (rect, node), layer, clip });
        self.boxes.len() - 1
    }

    /// Clip what follows; returns the clip to restore.
    pub fn push_clip(&mut self, rect: Rect, radius: [f32; 4]) -> u32 {
        let previous = self.clip;
        self.clips.push(Clip { rect, radius, parent: previous, matrix: None });
        self.clip = self.clips.len() as u32 - 1;
        previous
    }

    /// Rotate or scale what follows; returns the clip to restore.
    pub fn push_transform(&mut self, matrix: [f32; 4]) -> u32 {
        let previous = self.push_clip(Rect::default(), [0.0; 4]);
        self.clips[self.clip as usize].matrix = Some(matrix);
        previous
    }

    /// Start a new paint layer at `z`; returns what to restore afterwards.
    pub fn push_layer(&mut self, z: Option<i32>) -> (u32, u32) {
        let previous = (self.layer, self.context);
        self.sequence += 1;
        let mut key = self.layers[self.context as usize].clone();
        key.push((z.unwrap_or(0), self.sequence));
        self.layers.push(key);
        self.layer = self.layers.len() as u32 - 1;
        if z.is_some() {
            self.context = self.layer;
        }
        previous
    }

    pub fn pop_layer(&mut self, previous: (u32, u32)) {
        (self.layer, self.context) = previous;
    }

    pub fn radius(s: &Style, rect: Rect) -> [f32; 4] {
        let limit = (rect.w / 2.0).min(rect.h / 2.0).max(0.0);
        s.radius.map(|r| r.resolve(rect.w).clamp(0.0, limit))
    }

    pub fn faded(s: &Style, c: Color) -> Color {
        Color { a: (f32::from(c.a) * s.opacity).round() as u8, ..c }
    }

    /// Background, shadows and border of a box.
    pub fn decorate(&mut self, s: &Style, rect: Rect) {
        if !s.visible || s.opacity <= 0.0 || rect.w <= 0.0 && rect.h <= 0.0 {
            return;
        }
        let radius = Self::radius(s, rect);
        for shadow in s.shadows.iter().rev().filter(|x| !x.inset) {
            let shadow = Shadow { color: Self::faded(s, shadow.color), ..*shadow };
            self.emit(Item::Shadow { rect, shadow, radius: radius[0] });
        }
        let color = Self::faded(s, s.background);
        if let Some(mask) = &s.mask_image {
            // A masked box shows its background only through the image.
            if color.a > 0 {
                self.picture(mask, rect, Some(color));
            }
        } else {
            if color.a > 0 {
                self.emit(Item::Rect { rect, color, radius });
            }
            if let Some(image) = &s.background_image {
                self.picture(image, rect, None);
            }
            if let Some(g) = &s.gradient {
                self.emit(crate::gradient::item(g, rect, radius, s.opacity));
            }
        }
        if s.border_width.iter().any(|&w| w > 0.0) {
            let colors = s.border_color.map(|c| Self::faded(s, c));
            if colors.iter().zip(s.border_width).any(|(c, w)| w > 0.0 && c.a > 0) {
                self.emit(Item::Border { rect, widths: s.border_width, colors, dash: s.border_dash, radius });
            }
        }
    }

    /// Paint a `background-image` or `mask-image` layer over `area`.
    fn picture(&mut self, layer: &ImageLayer, area: Rect, mask: Option<Color>) {
        let Some(&(nw, nh)) = self.input.urls.get(&layer.url) else {
            if !self.wanted.iter().any(|w| w.url == layer.url) && self.wanted.len() < 256 {
                self.wanted.push(Wanted { url: layer.url.clone(), layer: layer.clone() });
            }
            return;
        };
        if nw <= 0.0 || nh <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
            return;
        }
        let (w, h) = match layer.fit {
            0 => {
                let w = layer.size.0.map(|l| l.resolve(area.w));
                let h = layer.size.1.map(|l| l.resolve(area.h));
                match (w, h) {
                    (Some(w), Some(h)) => (w, h),
                    (Some(w), None) => (w, w * nh / nw),
                    (None, Some(h)) => (h * nw / nh, h),
                    (None, None) => (nw, nh),
                }
            }
            fit => {
                let (kx, ky) = (area.w / nw, area.h / nh);
                let k = if fit > 0 { kx.max(ky) } else { kx.min(ky) };
                (nw * k, nh * k)
            }
        };
        if w < 0.5 || h < 0.5 {
            return;
        }
        // Percentages align the same point of the image and the area.
        let offset = |p: Len, free: f32| p.px + p.pct / 100.0 * free;
        let rect = Rect { x: area.x + offset(layer.position.0, area.w - w), y: area.y + offset(layer.position.1, area.h - h), w, h };
        let source = match mask {
            Some(c) => Source::Mask(layer.url.clone(), [c.r, c.g, c.b, c.a]),
            None => Source::Url(layer.url.clone()),
        };
        // The painted region: the whole area along repeating axes, else the one tile.
        let span = |repeat: bool, a: f32, al: f32, r: f32, rl: f32| {
            if repeat { (a, al) } else { (r.max(a), ((r + rl).min(a + al) - r.max(a)).max(0.0)) }
        };
        let (x, cw) = span(layer.repeat.0, area.x, area.w, rect.x, rect.w);
        let (y, ch) = span(layer.repeat.1, area.y, area.h, rect.y, rect.h);
        if cw > 0.0 && ch > 0.0 {
            self.emit(Item::Image { rect, area: Rect { x, y, w: cw, h: ch }, tile: Some((w, h)), source });
        }
    }

    /// Sort into stacking order and turn clip references into push/pop items.
    pub fn finish(mut self, width: f32, height: f32, background: Color) -> DisplayList {
        let layers = std::mem::take(&mut self.layers);
        let order = |a: u32, b: u32| {
            let (a, b) = (&layers[a as usize], &layers[b as usize]);
            // A context's own content sits at (0, 0): under positive and zero
            // layers, over negative ones.
            (0..a.len().max(b.len()))
                .map(|i| a.get(i).copied().unwrap_or((0, 0)).cmp(&b.get(i).copied().unwrap_or((0, 0))))
                .find(|o| o.is_ne())
                .unwrap_or(std::cmp::Ordering::Equal)
        };
        self.items.sort_by(|a, b| order(a.layer, b.layer));
        self.boxes.sort_by(|a, b| order(a.layer, b.layer));

        let chain = |mut c: u32| {
            let mut out = Vec::new();
            while c != 0 {
                out.push(c);
                c = self.clips[c as usize].parent;
            }
            out.reverse();
            out
        };
        let mut items = Vec::with_capacity(self.items.len());
        let mut open: Vec<u32> = Vec::new();
        let mut current = 0;
        for e in self.items {
            if e.clip != current {
                current = e.clip;
                let next = chain(current);
                let same = open.iter().zip(&next).take_while(|(a, b)| a == b).count();
                items.extend(std::iter::repeat_n(Item::PopClip, open.len() - same));
                for &c in &next[same..] {
                    let clip = &self.clips[c as usize];
                    items.push(match clip.matrix {
                        Some(matrix) => Item::PushTransform { rect: clip.rect, matrix },
                        None => Item::PushClip { rect: clip.rect, radius: clip.radius },
                    });
                }
                open = next;
            }
            items.push(e.value);
        }
        items.extend(std::iter::repeat_n(Item::PopClip, open.len()));

        // Clipped-away parts of a box can't be hit.
        let mut boxes = Vec::with_capacity(self.boxes.len());
        let mut bottom = height;
        for e in self.boxes {
            let (mut r, node) = e.value;
            let mut c = e.clip;
            while c != 0 {
                let clip = &self.clips[c as usize];
                c = clip.parent;
                if clip.matrix.is_some() {
                    continue;
                }
                let (x, y) = (r.x.max(clip.rect.x), r.y.max(clip.rect.y));
                r = Rect { x, y, w: ((r.x + r.w).min(clip.rect.x + clip.rect.w) - x).max(0.0), h: ((r.y + r.h).min(clip.rect.y + clip.rect.h) - y).max(0.0) };
            }
            if r.w > 0.0 && r.h > 0.0 {
                bottom = bottom.max(r.y + r.h);
            }
            boxes.push((r, node));
        }
        let scrollers = self
            .scrollers
            .iter()
            .filter_map(|&(node, offset, max)| {
                let rect = boxes.iter().find(|b| b.1 == node)?.0;
                (rect.w > 0.0 && rect.h > 0.0).then_some(Scroller { node, rect, offset, max })
            })
            .collect();
        DisplayList { items, boxes, scrollers, width, height: bottom, background, wanted: self.wanted }
    }
}
