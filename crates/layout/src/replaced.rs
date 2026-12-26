//! Boxes whose content comes from outside CSS, and list markers.

use crate::{Cx, Edges, Item, Rect, Source, border_size};
use rz_css::{Color, Display, Len, ListStyle, ObjectFit, Style};
use rz_dom::NodeId;

impl<'a> Cx<'a, '_> {
    fn label(&self, n: NodeId) -> &'a str {
        let doc = self.input.doc;
        match doc.attr(n, "type").unwrap_or("text") {
            "submit" => doc.attr(n, "value").unwrap_or("Submit"),
            "reset" => doc.attr(n, "value").unwrap_or("Reset"),
            "checkbox" | "radio" | "hidden" | "password" | "range" | "color" | "file" | "image" => "",
            _ => doc.attr(n, "value").or_else(|| doc.attr(n, "placeholder")).unwrap_or(""),
        }
    }

    /// Natural content size of a replaced element.
    fn natural(&mut self, n: NodeId, s: &Style) -> (f32, f32) {
        if let Some(&size) = self.input.images.get(&n) {
            return size;
        }
        let doc = self.input.doc;
        let line = (s.font_size * s.line_height).round();
        let number = |a: &str| doc.attr(n, a).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
        match doc.tag(n) {
            Some("input") => match doc.attr(n, "type").unwrap_or("text") {
                "checkbox" | "radio" => (13.0, 13.0),
                "submit" | "button" | "reset" => (self.text_width(s, self.label(n)), line),
                _ => (number("size").map_or(150.0, |c| c.clamp(1.0, 200.0) * s.font_size * 0.5), line),
            },
            Some("select") => {
                let widest = doc
                    .descendants(n)
                    .filter(|&d| doc.tag(d) == Some("option"))
                    .take(500)
                    .map(|o| self.text_width(s, doc.text_content(o).trim()))
                    .fold(0.0, f32::max);
                (widest + 20.0, line)
            }
            Some("textarea") => {
                let cols = number("cols").map_or(200.0, |c| c.clamp(1.0, 500.0) * s.font_size * 0.6);
                (cols, line * number("rows").unwrap_or(2.0).clamp(1.0, 100.0))
            }
            Some("canvas") => (number("width").unwrap_or(300.0), number("height").unwrap_or(150.0)),
            Some("svg") => {
                let view: Vec<f32> = doc
                    .attr(n, "viewBox")
                    .or_else(|| doc.attr(n, "viewbox"))
                    .map(|v| v.split(|c: char| c.is_whitespace() || c == ',').filter_map(|p| p.parse().ok()).collect())
                    .unwrap_or_default();
                match (number("width"), number("height"), view.as_slice()) {
                    (Some(w), Some(h), _) => (w, h),
                    (w, h, &[_, _, vw, vh]) if vw > 0.0 && vh > 0.0 => match (w, h) {
                        (Some(w), _) => (w, w * vh / vw),
                        (_, Some(h)) => (h * vw / vh, h),
                        _ => (vw, vh),
                    },
                    (w, h, _) => (w.unwrap_or(300.0), h.unwrap_or(150.0)),
                }
            }
            Some("img") => {
                let alt = doc.attr(n, "alt").unwrap_or("");
                if alt.is_empty() { (0.0, 0.0) } else { (self.text_width(s, alt), line) }
            }
            _ => (300.0, 150.0),
        }
    }

    /// Border-box size of replaced box `b`.
    pub fn replaced_size(&mut self, b: usize, cw: f32, ch: Option<f32>) -> (f32, f32) {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = &n.style;
        let e = Edges::of(s, cw);
        let (nw, nh) = self.natural(n.dom, s);
        let has_ratio = matches!(self.input.doc.tag(n.dom), Some("img" | "canvas" | "svg" | "video")) && nw > 0.0 && nh > 0.0;
        // `cw` of zero means an intrinsic measurement: percentages are unknown.
        let usable = |l: Len| l.pct == 0.0 || cw > 0.0;
        let content = |l: Len, base: f32, inner: f32| (border_size(s, l, base, inner) - inner).max(0.0);
        let width = s.width.filter(|&w| usable(w)).map(|w| content(w, cw, e.inner_w()));
        let height = s.height.filter(|h| h.pct == 0.0 || ch.is_some()).map(|h| content(h, ch.unwrap_or(0.0), e.inner_h()));
        let (mut w, mut h) = match (width, height) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, if has_ratio { w * nh / nw } else { nh }),
            (None, Some(h)) => (if has_ratio { h * nw / nh } else { nw }, h),
            (None, None) => (nw, nh),
        };
        let max_w = s.max_width.filter(|&v| usable(v)).map(|v| content(v, cw, e.inner_w()));
        let min_w = s.min_width.filter(|&v| usable(v)).map(|v| content(v, cw, e.inner_w()));
        let limited = max_w.map_or(w, |m| w.min(m)).max(min_w.unwrap_or(0.0));
        if limited != w {
            if has_ratio && height.is_none() && w > 0.0 {
                h *= limited / w;
            }
            w = limited;
        }
        let max_h = s.max_height.filter(|v| v.pct == 0.0 || ch.is_some()).map(|v| content(v, ch.unwrap_or(0.0), e.inner_h()));
        let min_h = s.min_height.filter(|v| v.pct == 0.0 || ch.is_some()).map(|v| content(v, ch.unwrap_or(0.0), e.inner_h()));
        let limited = max_h.map_or(h, |m| h.min(m)).max(min_h.unwrap_or(0.0));
        if limited != h {
            if has_ratio && width.is_none() && h > 0.0 {
                w *= limited / h;
            }
            h = limited;
        }
        (w + e.inner_w(), h + e.inner_h())
    }

    /// The y of the text baseline inside a form control.
    pub fn replaced_baseline(&mut self, b: usize, r: Rect) -> Option<f32> {
        let n = &self.nodes[b];
        let doc = self.input.doc;
        match doc.tag(n.dom) {
            Some("input") if !matches!(doc.attr(n.dom, "type"), Some("checkbox" | "radio" | "image")) => Some(self.centred_baseline(&n.style, r)),
            Some("select") => Some(self.centred_baseline(&n.style, r)),
            _ => None,
        }
    }

    fn centred_baseline(&mut self, s: &Style, r: Rect) -> f32 {
        let spec = self.spec(s);
        let (a, d) = self.fonts.line_metrics(spec, s.font_size);
        r.y + (r.h - a - d) / 2.0 + a
    }

    /// Paint the inside of a replaced box.
    pub fn replaced(&mut self, b: usize, r: Rect) {
        let nodes = self.nodes;
        let n = &nodes[b];
        let s = n.style.clone();
        let dom = n.dom;
        let doc = self.input.doc;
        let line = s.font_size * s.line_height;
        let full = [0.0; 4];
        match doc.tag(dom) {
            Some("img" | "canvas" | "svg") if self.input.images.contains_key(&dom) || doc.tag(dom) == Some("canvas") => {
                let (nw, nh) = self.input.images.get(&dom).copied().unwrap_or((r.w, r.h));
                let fit = |k: f32| Rect { x: r.x + (r.w - nw * k) / 2.0, y: r.y + (r.h - nh * k) / 2.0, w: nw * k, h: nh * k };
                let (kx, ky) = (r.w / nw.max(1.0), r.h / nh.max(1.0));
                let rect = match s.object_fit {
                    ObjectFit::Fill => r,
                    ObjectFit::Contain => fit(kx.min(ky)),
                    ObjectFit::Cover => fit(kx.max(ky)),
                    ObjectFit::None => fit(1.0),
                    ObjectFit::ScaleDown => fit(kx.min(ky).min(1.0)),
                };
                // Inline SVG drawings keep their aspect ratio.
                let rect = if doc.tag(dom) == Some("svg") && s.object_fit == ObjectFit::Fill { fit(kx.min(ky)) } else { rect };
                self.emit(Item::Image { rect, area: r, tile: None, source: Source::Node(dom) });
            }
            Some("img") => {
                if let Some(alt) = doc.attr(dom, "alt").filter(|a| !a.is_empty()) {
                    let previous = self.push_clip(r, full);
                    let baseline = self.centred_baseline(&s, Rect { h: line.min(r.h), ..r });
                    self.draw_text(&s, alt, r.x, baseline);
                    self.clip = previous;
                }
            }
            Some("svg") => {}
            Some("iframe") => self.emit(Item::Frame { rect: r, node: dom }),
            Some("input") => {
                let ty = doc.attr(dom, "type").unwrap_or("text");
                if matches!(ty, "checkbox" | "radio") {
                    if doc.attr(dom, "checked").is_some() {
                        let mark = Rect { x: r.x + 2.0, y: r.y + 2.0, w: (r.w - 4.0).max(0.0), h: (r.h - 4.0).max(0.0) };
                        let radius = [if ty == "radio" { mark.w / 2.0 } else { 1.0 }; 4];
                        self.emit(Item::Rect { rect: mark, color: Color::rgb(0, 90, 220), radius });
                    }
                    return;
                }
                let value = doc.attr(dom, "value").unwrap_or("");
                let button = matches!(ty, "submit" | "reset" | "button");
                let mut placeholder = value.is_empty() && !button;
                let masked;
                let label = if ty == "password" && !value.is_empty() {
                    masked = "•".repeat(value.chars().count().min(500));
                    placeholder = false;
                    masked.as_str()
                } else if ty == "password" {
                    doc.attr(dom, "placeholder").unwrap_or("")
                } else {
                    self.label(dom)
                };
                if !label.is_empty() {
                    let mut style = (*s).clone();
                    if placeholder {
                        style.color = Color::rgb(117, 117, 117);
                    }
                    let x = if button { r.x + ((r.w - self.text_width(&style, label)) / 2.0).max(0.0) } else { r.x };
                    let previous = self.push_clip(r, full);
                    let baseline = self.centred_baseline(&style, r);
                    self.draw_text(&style, label, x, baseline);
                    self.clip = previous;
                }
                if doc.attr(dom, "data-rz-caret").is_some() && !button {
                    let typed = if placeholder { 0.0 } else { self.text_width(&s, label) };
                    self.caret(&s, r.x + typed.min((r.w - 1.0).max(0.0)), r.y + (r.h - s.font_size * 1.2) / 2.0);
                }
            }
            Some("textarea") => {
                let text = doc.text_content(dom);
                let previous = self.push_clip(r, full);
                for (i, l) in text.lines().take(1000).enumerate() {
                    let baseline = self.centred_baseline(&s, Rect { y: r.y + i as f32 * line, h: line, ..r });
                    self.draw_text(&s, l, r.x, baseline);
                }
                if doc.attr(dom, "data-rz-caret").is_some() {
                    let last = text.split('\n').count().saturating_sub(1);
                    let typed = self.text_width(&s, text.split('\n').next_back().unwrap_or(""));
                    self.caret(&s, r.x + typed, r.y + last as f32 * line);
                }
                self.clip = previous;
            }
            Some("select") => {
                let options: Vec<NodeId> = doc.descendants(dom).filter(|&d| doc.tag(d) == Some("option")).collect();
                let chosen = options.iter().find(|&&o| doc.attr(o, "selected").is_some()).or(options.first());
                let baseline = self.centred_baseline(&s, r);
                if let Some(&o) = chosen {
                    let label = doc.text_content(o);
                    let previous = self.push_clip(r, full);
                    self.draw_text(&s, label.trim(), r.x, baseline);
                    self.clip = previous;
                }
                self.draw_text(&s, "▾", r.x + r.w - s.font_size * 0.7, baseline);
            }
            // Frames and video are not rendered; show a placeholder.
            _ => self.emit(Item::Rect { rect: r, color: Color { r: 128, g: 128, b: 128, a: 40 }, radius: full }),
        }
    }

    pub fn marker_label(&self, b: usize) -> String {
        let n = &self.nodes[b];
        let doc = self.input.doc;
        let number = || {
            if let Some(v) = doc.attr(n.dom, "value").and_then(|v| v.parse::<i64>().ok()) {
                return v;
            }
            let before = std::iter::successors(doc.node(n.dom).prev, |&p| doc.node(p).prev).filter(|&p| doc.tag(p) == Some("li")).count();
            let start = doc.node(n.dom).parent.and_then(|p| doc.attr(p, "start")).and_then(|v| v.parse::<i64>().ok()).unwrap_or(1);
            start.saturating_add(before as i64)
        };
        let alpha = |mut v: i64| {
            let mut out = Vec::new();
            while v > 0 && out.len() < 16 {
                v -= 1;
                out.push(b'a' + (v % 26) as u8);
                v /= 26;
            }
            out.reverse();
            String::from_utf8(out).unwrap_or_default()
        };
        let roman = |mut v: i64| {
            if !(1..4000).contains(&v) {
                return v.to_string();
            }
            let mut out = String::new();
            for (value, digits) in
                [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")]
            {
                while v >= value {
                    out.push_str(digits);
                    v -= value;
                }
            }
            out
        };
        match n.style.list_style {
            ListStyle::None => String::new(),
            ListStyle::Disc => "•".to_owned(),
            ListStyle::Circle => "◦".to_owned(),
            ListStyle::Square => "▪".to_owned(),
            ListStyle::Decimal => format!("{}.", number()),
            ListStyle::LowerAlpha => format!("{}.", alpha(number())),
            ListStyle::UpperAlpha => format!("{}.", alpha(number()).to_ascii_uppercase()),
            ListStyle::LowerRoman => format!("{}.", roman(number())),
            ListStyle::UpperRoman => format!("{}.", roman(number()).to_ascii_uppercase()),
        }
    }

    /// The marker to the left of a list item.
    pub fn marker(&mut self, b: usize, x: f32, baseline: Option<f32>, top: f32) {
        let nodes = self.nodes;
        let s = &nodes[b].style;
        if s.display != Display::ListItem {
            return;
        }
        let label = self.marker_label(b);
        if label.is_empty() {
            return;
        }
        let spec = self.spec(s);
        let (a, d) = self.fonts.line_metrics(spec, s.font_size);
        let baseline = baseline.unwrap_or(top + (s.font_size * s.line_height - a - d) / 2.0 + a);
        let w = self.text_width(s, &label);
        self.draw_text(s, &label, x - w - s.font_size * 0.45, baseline);
    }
}

impl crate::Cx<'_, '_> {
    /// The insertion bar of the focused text field.
    fn caret(&mut self, style: &rz_css::Style, x: f32, y: f32) {
        let rect = crate::Rect { x, y, w: 1.5, h: style.font_size * 1.2 };
        self.emit(crate::Item::Rect { rect, color: style.color, radius: [0.0; 4] });
    }
}
