//! Table layout: automatic column widths, row and column spans.

use crate::block::{Floats, Frame, Space};
use crate::tree::{Kind, out_of_flow};
use crate::{Cx, Edges, Pending, Rect, resolve_height};
use rz_css::{Display, VerticalAlign};
use std::collections::HashSet;

const MAX_COLUMNS: usize = 1000;

struct Cell {
    node: usize,
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
}

struct Table {
    captions: Vec<usize>,
    /// Row box and its group box, in display order.
    rows: Vec<(usize, Option<usize>)>,
    cells: Vec<Cell>,
    columns: usize,
}

#[derive(Default, Clone, Copy)]
struct Column {
    min: f32,
    max: f32,
    percent: f32,
    fixed: bool,
}

impl Cx<'_, '_> {
    fn table_model(&mut self, b: usize, origin: (f32, f32)) -> Table {
        let nodes = self.nodes;
        let doc = self.input.doc;
        let mut captions = Vec::new();
        let (mut head, mut body, mut foot) = (Vec::new(), Vec::new(), Vec::new());
        for &c in &nodes[b].children {
            let n = &nodes[c];
            if out_of_flow(&n.style) {
                self.pending.push(Pending { node: c, static_pos: origin, context: self.context });
                continue;
            }
            match n.style.display {
                Display::TableCaption => captions.push(c),
                Display::TableRow => body.push((c, None)),
                Display::TableRowGroup => {
                    let rows = n.children.iter().filter(|&&r| nodes[r].style.display == Display::TableRow).map(|&r| (r, Some(c)));
                    match doc.tag(n.dom) {
                        Some("thead") => head.extend(rows),
                        Some("tfoot") => foot.extend(rows),
                        _ => body.extend(rows),
                    }
                }
                _ => {}
            }
        }
        head.append(&mut body);
        head.append(&mut foot);
        let rows = head;
        let span = |node: usize, name: &str, limit: usize| {
            let n = &nodes[node];
            if n.anonymous {
                return 1;
            }
            doc.attr(n.dom, name).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, limit)
        };
        let mut cells = Vec::new();
        let mut taken: HashSet<(usize, usize)> = HashSet::new();
        let mut columns = 0;
        for (row, &(r, _)) in rows.iter().enumerate() {
            let mut col = 0;
            for &c in &nodes[r].children {
                if out_of_flow(&nodes[c].style) {
                    self.pending.push(Pending { node: c, static_pos: origin, context: self.context });
                    continue;
                }
                while taken.contains(&(row, col)) {
                    col += 1;
                }
                if col >= MAX_COLUMNS || cells.len() >= 100_000 {
                    break;
                }
                let cols = span(c, "colspan", MAX_COLUMNS - col);
                let height = span(c, "rowspan", 1000).min(rows.len() - row);
                for y in row + 1..row + height {
                    for x in col..col + cols.min(100) {
                        taken.insert((y, x));
                    }
                }
                cells.push(Cell { node: c, row, col, rows: height, cols });
                col += cols;
                columns = columns.max(col);
            }
        }
        Table { captions, rows, cells, columns }
    }

    /// Horizontal and vertical space between cells.
    fn spacing(&self, b: usize, t: &Table) -> (f32, f32) {
        let s = &self.nodes[b].style;
        if !s.border_collapse {
            return s.border_spacing;
        }
        // Collapsed borders: neighbouring cells overlap by one border.
        let first = t.cells.first().map_or([0.0; 4], |c| self.nodes[c.node].style.border_width);
        (-first[3].min(first[1]), -first[0].min(first[2]))
    }

    fn columns(&mut self, t: &Table) -> Vec<Column> {
        let nodes = self.nodes;
        let mut columns = vec![Column::default(); t.columns];
        let mut spanning: Vec<&Cell> = Vec::new();
        for cell in &t.cells {
            if cell.cols > 1 {
                spanning.push(cell);
                continue;
            }
            let s = nodes[cell.node].style.clone();
            let (min, max) = self.min_max(cell.node);
            let column = &mut columns[cell.col];
            column.min = column.min.max(min);
            column.max = column.max.max(max);
            if let Some(w) = s.width {
                if w.pct > 0.0 {
                    column.percent = column.percent.max(w.pct);
                } else {
                    let e = Edges::of(&s, 0.0);
                    let w = w.px + if s.border_box { 0.0 } else { e.inner_w() };
                    column.max = column.min.max(w);
                    column.fixed = true;
                }
            }
        }
        spanning.sort_by_key(|c| c.cols);
        for cell in spanning {
            let (min, max) = self.min_max(cell.node);
            let range = cell.col..(cell.col + cell.cols).min(t.columns);
            let share = range.len() as f32;
            for (need, pick) in [(min, 0), (max, 1)] {
                let have: f32 = columns[range.clone()].iter().map(|c| if pick == 0 { c.min } else { c.max }).sum();
                if need > have {
                    let weight: f32 = columns[range.clone()].iter().map(|c| c.max).sum();
                    for c in &mut columns[range.clone()] {
                        let k = if weight > 0.0 { c.max / weight } else { 1.0 / share };
                        if pick == 0 {
                            c.min += (need - have) * k;
                        } else {
                            c.max += (need - have) * k;
                        }
                    }
                }
            }
        }
        for c in &mut columns {
            c.max = c.max.max(c.min);
        }
        columns
    }

    pub fn table_min_max(&mut self, b: usize) -> (f32, f32) {
        let mark = self.mark();
        let t = self.table_model(b, (0.0, 0.0));
        self.rollback(mark);
        // A fixed table with a width of its own never grows for its content.
        let style = &self.nodes[b].style;
        if style.table_fixed && style.width.is_some() {
            return (0.0, 0.0);
        }
        let columns = self.columns(&t);
        let (spacing, _) = self.spacing(b, &t);
        let gaps = if t.columns > 0 { spacing * (t.columns + 1) as f32 } else { 0.0 };
        let min: f32 = columns.iter().map(|c| c.min).sum::<f32>() + gaps;
        let mut max: f32 = columns.iter().map(|c| c.max).sum::<f32>() + gaps;
        // Percentage columns ask for a table wide enough to honour them.
        for c in columns.iter().filter(|c| c.percent > 0.0 && c.percent < 100.0) {
            max = max.max(c.max * 100.0 / c.percent);
        }
        let caption = t.captions.iter().map(|&c| self.min_max(c).0).fold(0.0, f32::max);
        (min.max(caption), max.max(caption))
    }

    pub fn table(&mut self, b: usize, content: Rect, ch: Option<f32>) -> Frame {
        let nodes = self.nodes;
        let t = self.table_model(b, (content.x, content.y));
        let mut y = content.y;
        for &c in &t.captions {
            let w = self.used_width(c, content.w, false);
            let e = Edges::of(&nodes[c].style, content.w);
            let space = Space { x: content.x + e.margin[3], y: y + e.margin[0], w, h: None, cw: content.w, ch: None };
            let frame = self.boxed(c, space, &mut Floats::default());
            y += frame.h + e.margin_h();
        }
        let mut result = Frame::default();
        if t.columns == 0 {
            result.h = y - content.y;
            return result;
        }
        let fixed = nodes[b].style.table_fixed && nodes[b].style.width.is_some();
        // A fixed table takes its widths from the first row alone.
        let columns = if fixed { vec![Column::default(); t.columns] } else { self.columns(&t) };
        let (sx, sy) = self.spacing(b, &t);
        let available = (content.w - sx * (t.columns + 1) as f32).max(0.0);

        // Percentage columns first, then the rest by their content.
        let mut widths = vec![0.0f32; t.columns];
        let mut remaining = available;
        if fixed {
            let mut set = vec![false; t.columns];
            for cell in t.cells.iter().filter(|c| c.row == 0) {
                let s = &nodes[cell.node].style;
                let Some(w) = s.width else { continue };
                let extra = if s.border_box { 0.0 } else { Edges::of(s, content.w).inner_w() };
                let range = cell.col..(cell.col + cell.cols).min(t.columns);
                let each = (w.resolve(available) + extra) / range.len().max(1) as f32;
                for i in range {
                    widths[i] = each.min(remaining.max(0.0));
                    remaining -= widths[i];
                    set[i] = true;
                }
            }
            let unset = set.iter().filter(|s| !**s).count();
            let share = remaining.max(0.0) / if unset > 0 { unset } else { t.columns } as f32;
            for (w, set) in widths.iter_mut().zip(set) {
                if unset == 0 || !set {
                    *w += share;
                }
            }
        }
        for (w, c) in widths.iter_mut().zip(&columns).filter(|x| x.1.percent > 0.0) {
            *w = (available * c.percent / 100.0).max(c.min).min(remaining.max(c.min));
            remaining -= *w;
        }
        let rest: Vec<usize> = (0..t.columns).filter(|&i| !fixed && columns[i].percent <= 0.0).collect();
        let min: f32 = rest.iter().map(|&i| columns[i].min).sum();
        let max: f32 = rest.iter().map(|&i| columns[i].max).sum();
        if fixed {
            // Already set above.
        } else if max <= remaining {
            // Surplus goes to columns without a set width, in proportion to content.
            let mut growing: Vec<usize> = rest.iter().copied().filter(|&i| !columns[i].fixed).collect();
            if growing.is_empty() {
                growing = if rest.is_empty() { (0..t.columns).collect() } else { rest.clone() };
            }
            for &i in &rest {
                widths[i] = columns[i].max;
            }
            let surplus = if rest.is_empty() { remaining.max(0.0) } else { remaining - max };
            let weight: f32 = growing.iter().map(|&i| columns[i].max).sum();
            for &i in &growing {
                widths[i] += surplus * if weight > 0.0 { columns[i].max / weight } else { 1.0 / growing.len() as f32 };
            }
        } else {
            let k = if max > min { ((remaining - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 };
            for &i in &rest {
                widths[i] = columns[i].min + (columns[i].max - columns[i].min) * k;
            }
        }
        let mut xs = Vec::with_capacity(t.columns);
        let mut x = content.x + sx;
        for w in &widths {
            xs.push(x);
            x += w + sx;
        }
        let width_of = |c: &Cell| widths[c.col..(c.col + c.cols).min(t.columns)].iter().sum::<f32>() + sx * (c.cols - 1) as f32;

        // Row heights from the cells, then any set heights.
        let measured: Vec<f32> = t.cells.iter().map(|c| self.measure_height(c.node, width_of(c), content.w, None).0).collect();
        let mut heights: Vec<f32> = t
            .rows
            .iter()
            .map(|&(r, _)| nodes[r].style.height.filter(|h| h.pct == 0.0).map_or(0.0, |h| h.px))
            .collect();
        for (c, &h) in t.cells.iter().zip(&measured).filter(|(c, _)| c.rows == 1) {
            heights[c.row] = heights[c.row].max(h);
        }
        for (c, &h) in t.cells.iter().zip(&measured).filter(|(c, _)| c.rows > 1) {
            let range = c.row..c.row + c.rows;
            let have: f32 = heights[range.clone()].iter().sum::<f32>() + sy * (c.rows - 1) as f32;
            if h > have {
                heights[range.end - 1] += h - have;
            }
        }
        if let Some(total) = ch {
            let used: f32 = heights.iter().sum::<f32>() + sy * (heights.len() + 1) as f32 + (y - content.y);
            if total > used && !heights.is_empty() {
                let extra = (total - used) / heights.len() as f32;
                heights.iter_mut().for_each(|h| *h += extra);
            }
        }
        let mut ys = Vec::with_capacity(heights.len());
        y += sy;
        for h in &heights {
            ys.push(y);
            y += h + sy;
        }

        // Row group and row backgrounds lie under the cells.
        let row_width = x - content.x - sx * 2.0;
        for (i, &(r, group)) in t.rows.iter().enumerate() {
            let rect = Rect { x: content.x + sx, y: ys[i], w: row_width, h: heights[i] };
            if let Some(g) = group {
                self.decorate(&nodes[g].style, rect);
                if !nodes[g].anonymous {
                    self.hit_box(rect, nodes[g].dom);
                }
            }
            self.decorate(&nodes[r].style, rect);
            if !nodes[r].anonymous {
                self.hit_box(rect, nodes[r].dom);
            }
        }
        for (cell, &natural) in t.cells.iter().zip(&measured) {
            let w = width_of(cell);
            let end = (cell.row + cell.rows - 1).min(heights.len() - 1);
            let h = ys[end] + heights[end] - ys[cell.row];
            let s = nodes[cell.node].style.clone();
            let mark = self.mark();
            let own = if nodes[cell.node].kind == Kind::Replaced { None } else { resolve_height(&s, s.height, None, Edges::of(&s, content.w).inner_h()) };
            let space = Space { x: xs[cell.col], y: ys[cell.row], w, h: Some(own.map_or(h, |o| o.max(h))), cw: content.w, ch: None };
            let frame = self.boxed(cell.node, space, &mut Floats::default());
            let free = (h - natural).max(0.0);
            let dy = match s.vertical_align {
                VerticalAlign::Middle => free / 2.0,
                VerticalAlign::Bottom => free,
                _ => 0.0,
            };
            self.stretch(frame, mark, h, dy);
            if result.baseline.is_none() {
                result.baseline = frame.baseline.map(|v| space.y - content.y + v + dy);
                result.last_baseline = result.baseline;
            }
        }
        result.h = y - content.y;
        result
    }
}
