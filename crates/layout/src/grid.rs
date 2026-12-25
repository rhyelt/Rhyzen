//! Grid layout: placement, then track sizing for columns and rows.

use crate::block::{Floats, Frame, Space};
use crate::flex::distribute;
use crate::tree::{Kind, out_of_flow};
use crate::{Cx, Edges, Pending, Rect, clamp_height, clamp_width, resolve_height};
use rz_css::{Align, Breadth, Grid, GridLine, Justify, Style, Track, TrackList};
use std::collections::HashSet;

const MAX_LINES: usize = 1000;

#[derive(Clone, Copy)]
struct Placed {
    node: usize,
    row: usize,
    rows: usize,
    col: usize,
    cols: usize,
}

/// The explicit tracks, with `repeat(auto-fill)` expanded into `available`.
fn expand(list: &TrackList, available: Option<f32>, gap: f32) -> Vec<Track> {
    let mut tracks = list.tracks.clone();
    if let Some((at, repeat, _)) = &list.auto_repeat {
        let fixed = |t: &Track| match (t.min, t.max) {
            (_, Breadth::Len(l)) | (Breadth::Len(l), _) => l.resolve(available.unwrap_or(0.0)),
            _ => 0.0,
        };
        let size: f32 = repeat.iter().map(|t| fixed(t) + gap).sum();
        let taken: f32 = tracks.iter().map(|t| fixed(t) + gap).sum();
        let count = match available {
            Some(a) if size > 0.0 => ((a + gap - taken) / size).floor().clamp(1.0, 200.0) as usize,
            _ => 1,
        };
        let extra: Vec<Track> = std::iter::repeat_n(repeat, count).flatten().copied().collect();
        let at = (*at).min(tracks.len());
        tracks.splice(at..at, extra);
    }
    tracks
}

/// A line number as a track index, and a span, from a pair of placements.
fn resolve_axis(start: &GridLine, end: &GridLine, grid: &Grid, list: &TrackList, explicit: usize, rows: bool) -> (Option<usize>, usize) {
    let index = |line: &GridLine, is_end: bool| -> Option<i64> {
        match line {
            GridLine::Line(n) if *n > 0 => Some(i64::from(*n) - 1),
            GridLine::Line(n) => Some(explicit as i64 + 1 + i64::from(*n)),
            GridLine::Named(name) => {
                let area = grid.areas.iter().find(|a| *a.name == **name).map(|a| if rows { a.rows } else { a.cols });
                if let Some((from, to)) = area {
                    return Some(i64::from(if is_end { to } else { from }) - 1);
                }
                let suffix = format!("{name}-{}", if is_end { "end" } else { "start" });
                list.names
                    .iter()
                    .find(|(n, _)| **n == *suffix || **n == **name)
                    .map(|&(_, at)| at as i64)
                    .or_else(|| {
                        let area = grid.areas.iter().find(|a| suffix.strip_suffix("-start") == Some(&a.name) || suffix.strip_suffix("-end") == Some(&a.name))?;
                        let range = if rows { area.rows } else { area.cols };
                        Some(i64::from(if is_end { range.1 } else { range.0 }) - 1)
                    })
            }
            _ => None,
        }
    };
    let clamp = |v: i64| v.clamp(0, MAX_LINES as i64 - 1) as usize;
    let span = |l: &GridLine| match l {
        GridLine::Span(n) => (*n as usize).clamp(1, MAX_LINES),
        _ => 1,
    };
    match (index(start, false), index(end, true)) {
        (Some(a), Some(b)) => {
            let (a, b) = (clamp(a.min(b)), clamp(a.max(b)));
            (Some(a), (b - a).max(1))
        }
        (Some(a), None) => (Some(clamp(a)), span(end)),
        (None, Some(b)) => (Some(clamp(b - span(start) as i64)), span(start)),
        (None, None) => (None, span(start).max(span(end))),
    }
}

/// Sizes of the tracks. `items` are (first track, span, min-content, max-content).
fn size_tracks(tracks: &[Track], items: &[(usize, usize, f32, f32)], available: Option<f32>, gap: f32, stretch: bool) -> Vec<f32> {
    let n = tracks.len();
    let base_of = |l: rz_css::Len| l.resolve(available.unwrap_or(0.0)).max(0.0);
    let mut size = vec![0.0f32; n];
    let mut limit = vec![0.0f32; n];
    let mut content_min = vec![0.0f32; n];
    let mut content_max = vec![0.0f32; n];
    for &(start, span, min, max) in items {
        if span == 1 && start < n {
            content_min[start] = content_min[start].max(min);
            content_max[start] = content_max[start].max(max);
        }
    }
    // Items across several tracks widen the flexible-sized ones among them.
    let mut spanning: Vec<_> = items.iter().filter(|i| i.1 > 1 && i.0 < n).collect();
    spanning.sort_by_key(|i| i.1);
    for &&(start, span, min, max) in &spanning {
        let range = start..(start + span).min(n);
        if range.clone().any(|i| matches!(tracks[i].max, Breadth::Fr(_))) {
            continue;
        }
        let open: Vec<usize> = range.clone().filter(|&i| !matches!(tracks[i].max, Breadth::Len(_))).collect();
        if open.is_empty() {
            continue;
        }
        let gaps = gap * range.len().saturating_sub(1) as f32;
        for (content, need) in [(&mut content_min, min), (&mut content_max, max)] {
            let have: f32 = range.clone().map(|i| if let Breadth::Len(l) = tracks[i].max { base_of(l) } else { content[i] }).sum::<f32>() + gaps;
            if need > have {
                for &i in &open {
                    content[i] += (need - have) / open.len() as f32;
                }
            }
        }
    }
    for (i, t) in tracks.iter().enumerate() {
        size[i] = match t.min {
            Breadth::Len(l) => base_of(l),
            Breadth::MaxContent => content_max[i],
            _ => content_min[i],
        };
        limit[i] = match t.max {
            Breadth::Len(l) => base_of(l),
            Breadth::MinContent => content_min[i],
            Breadth::Fr(_) => size[i],
            _ => content_max[i],
        }
        .max(size[i]);
    }
    let gaps = gap * n.saturating_sub(1) as f32;
    let Some(space) = available.map(|a| (a - gaps).max(0.0)) else {
        return limit;
    };
    // Grow towards the limits.
    let free = space - size.iter().sum::<f32>();
    let wanted: f32 = (0..n).map(|i| limit[i] - size[i]).sum();
    if free > 0.0 && wanted > 0.0 {
        let k = (free / wanted).min(1.0);
        for i in 0..n {
            size[i] += (limit[i] - size[i]) * k;
        }
    }
    // Share what is left among `fr` tracks.
    let fr = |i: usize| match tracks[i].max {
        Breadth::Fr(f) => Some(f),
        _ => None,
    };
    let mut rigid = vec![false; n];
    for _ in 0..=n {
        let used: f32 = (0..n).filter(|&i| fr(i).is_none() || rigid[i]).map(|i| size[i]).sum();
        let total: f32 = (0..n).filter(|&i| !rigid[i]).filter_map(fr).sum();
        if total <= 0.0 {
            break;
        }
        let unit = (space - used).max(0.0) / total.max(1.0);
        let over: Vec<usize> = (0..n).filter(|&i| !rigid[i] && fr(i).is_some_and(|f| size[i] > f * unit)).collect();
        if over.is_empty() {
            for i in 0..n {
                if let Some(f) = fr(i).filter(|_| !rigid[i]) {
                    size[i] = f * unit;
                }
            }
            break;
        }
        for i in over {
            rigid[i] = true;
        }
    }
    if stretch {
        let free = space - size.iter().sum::<f32>();
        let autos: Vec<usize> = (0..n).filter(|&i| tracks[i].max == Breadth::Auto).collect();
        if free > 0.0 && !autos.is_empty() {
            for &i in &autos {
                size[i] += free / autos.len() as f32;
            }
        }
    }
    size
}

/// Where each track starts, relative to the content box.
fn positions(sizes: &[f32], available: Option<f32>, gap: f32, justify: Justify) -> Vec<f32> {
    let used: f32 = sizes.iter().sum::<f32>() + gap * sizes.len().saturating_sub(1) as f32;
    let (lead, between) = available.map_or((0.0, 0.0), |a| distribute(justify, a - used, sizes.len()));
    let mut at = lead;
    sizes
        .iter()
        .map(|s| {
            let here = at;
            at += s + gap + between;
            here
        })
        .collect()
}

impl Cx<'_, '_> {
    /// Assign every item its cells; returns the items and the column and row tracks.
    fn place(&mut self, b: usize, width: Option<f32>, height: Option<f32>, origin: (f32, f32)) -> (Vec<Placed>, Vec<Track>, Vec<Track>) {
        let nodes = self.nodes;
        let s = nodes[b].style.clone();
        let grid = s.grid.as_deref().cloned().unwrap_or_default();
        let mut cols = expand(&grid.columns, width, s.gap);
        let mut rows = expand(&grid.rows, height, s.row_gap);
        let implicit = |list: &[Track], i: usize| if list.is_empty() { Track::AUTO } else { list[i % list.len()] };
        let area_cols = grid.areas.iter().map(|a| a.cols.1 as usize - 1).max().unwrap_or(0).min(MAX_LINES);
        let area_rows = grid.areas.iter().map(|a| a.rows.1 as usize - 1).max().unwrap_or(0).min(MAX_LINES);
        for i in cols.len()..area_cols {
            cols.push(implicit(&grid.auto_columns, i));
        }
        for i in rows.len()..area_rows {
            rows.push(implicit(&grid.auto_rows, i));
        }
        let (explicit_cols, explicit_rows) = (cols.len(), rows.len());

        let mut items = Vec::new();
        for &c in &nodes[b].children {
            if out_of_flow(&nodes[c].style) {
                self.pending.push(Pending { node: c, static_pos: origin, context: self.context });
            } else {
                items.push(c);
            }
        }
        items.sort_by_key(|&c| nodes[c].style.order);
        let wanted: Vec<_> = items
            .iter()
            .map(|&c| {
                let none = Default::default();
                let place = nodes[c].style.grid.as_deref().map_or(&none, |g| &g.place);
                let place: &[GridLine; 4] = place;
                let row = resolve_axis(&place[0], &place[2], &grid, &grid.rows, explicit_rows, true);
                let col = resolve_axis(&place[1], &place[3], &grid, &grid.columns, explicit_cols, false);
                (c, row, col)
            })
            .collect();

        // Auto placement runs along the "minor" axis and wraps onto the next major track.
        let flip = grid.column_flow;
        let minor_count = wanted
            .iter()
            .map(|&(_, row, col)| {
                let (at, span) = if flip { row } else { col };
                at.map_or(span, |a| a + span)
            })
            .chain([if flip { explicit_rows } else { explicit_cols }, 1])
            .max()
            .unwrap_or(1)
            .min(MAX_LINES);
        let mut taken: HashSet<(usize, usize)> = HashSet::new();
        let mut placed: Vec<Option<Placed>> = vec![None; wanted.len()];
        let mut cursor = (0, 0);
        let mut budget = 2_000_000usize;
        // Fully placed items claim their cells first.
        for pass in 0..2 {
            for (i, &(node, row, col)) in wanted.iter().enumerate() {
                let (major, minor) = if flip { (col, row) } else { (row, col) };
                let fixed = major.0.is_some() && minor.0.is_some();
                if placed[i].is_some() || (pass == 0) != fixed {
                    continue;
                }
                let free = |taken: &HashSet<(usize, usize)>, a: usize, b: usize| (a..a + major.1.min(64)).all(|x| (b..b + minor.1.min(64)).all(|y| !taken.contains(&(x, y))));
                let (a, m) = match (major.0, minor.0) {
                    (Some(a), Some(m)) => (a, m),
                    (Some(a), None) => (a, (0..MAX_LINES).find(|&m| free(&taken, a, m)).unwrap_or(0)),
                    (None, fixed_minor) => {
                        let mut at = cursor;
                        if let Some(m) = fixed_minor {
                            if m < at.1 {
                                at.0 += 1;
                            }
                            at.1 = m;
                        }
                        while budget > 0 {
                            budget -= 1;
                            if fixed_minor.is_none() && at.1 + minor.1 > minor_count && at.1 > 0 {
                                at = (at.0 + 1, 0);
                                continue;
                            }
                            if free(&taken, at.0, at.1) {
                                break;
                            }
                            if fixed_minor.is_some() {
                                at.0 += 1;
                            } else {
                                at.1 += 1;
                            }
                        }
                        cursor = at;
                        at
                    }
                };
                let a = a.min(MAX_LINES - 1);
                for x in a..a + major.1.min(64) {
                    for y in m..m + minor.1.min(64) {
                        taken.insert((x, y));
                    }
                }
                let (row, rows, col, cols) = if flip { (m, minor.1, a, major.1) } else { (a, major.1, m, minor.1) };
                placed[i] = Some(Placed { node, row, rows, col, cols });
            }
        }
        let placed: Vec<Placed> = placed.into_iter().flatten().collect();
        let ncols = placed.iter().map(|p| p.col + p.cols).chain([cols.len()]).max().unwrap_or(0).min(MAX_LINES);
        let nrows = placed.iter().map(|p| p.row + p.rows).chain([rows.len()]).max().unwrap_or(0).min(MAX_LINES);
        for i in cols.len()..ncols {
            cols.push(implicit(&grid.auto_columns, i - explicit_cols));
        }
        for i in rows.len()..nrows {
            rows.push(implicit(&grid.auto_rows, i - explicit_rows));
        }
        // `auto-fit` collapses the repeated tracks nothing landed in.
        if grid.columns.auto_repeat.as_ref().is_some_and(|r| r.2) {
            let used = placed.iter().map(|p| p.col + p.cols).max().unwrap_or(0);
            cols.truncate(used.max(1));
        }
        (placed, cols, rows)
    }

    pub fn grid(&mut self, b: usize, content: Rect, ch: Option<f32>) -> Frame {
        let nodes = self.nodes;
        let s = nodes[b].style.clone();
        let (placed, cols, rows) = self.place(b, Some(content.w), ch, (content.x, content.y));
        let column_items: Vec<_> = placed
            .iter()
            .map(|p| {
                let (min, max) = self.min_max(p.node);
                (p.col, p.cols, min, max)
            })
            .collect();
        let stretch_cols = matches!(s.justify, Justify::Start | Justify::Stretch);
        let widths = size_tracks(&cols, &column_items, Some(content.w), s.gap, stretch_cols);
        let xs = positions(&widths, Some(content.w), s.gap, s.justify);
        let span = |starts: &[f32], sizes: &[f32], at: usize, n: usize| {
            let last = (at + n).min(sizes.len()).saturating_sub(1);
            match (starts.get(at), starts.get(last)) {
                (Some(&a), Some(&b)) => (a, b + sizes[last] - a),
                _ => (0.0, 0.0),
            }
        };

        // Item widths, then heights at those widths.
        let mut sized = Vec::new();
        for p in &placed {
            let style = nodes[p.node].style.clone();
            let (x, cell) = span(&xs, &widths, p.col, p.cols);
            let e = Edges::of(&style, cell);
            let replaced = nodes[p.node].kind == Kind::Replaced;
            let justify = style.justify_self.unwrap_or(s.justify_items);
            let auto_sides = style.margin[1].is_none() || style.margin[3].is_none();
            let w = if justify == Align::Stretch && style.width.is_none() && !auto_sides && !replaced {
                clamp_width(&style, cell - e.margin_w(), cell, e.inner_w())
            } else {
                self.used_width(p.node, cell, true)
            };
            let room = cell - w - e.margin_w();
            let dx = match (style.margin[3].is_none(), style.margin[1].is_none()) {
                (true, true) => room.max(0.0) / 2.0,
                (true, false) => room.max(0.0),
                (false, true) => 0.0,
                _ => match justify {
                    Align::Center => room / 2.0,
                    Align::End => room,
                    _ => 0.0,
                },
            };
            let h = self.measure_height(p.node, w, cell, None).0;
            sized.push((style, e, x + dx, cell, w, h));
        }
        let row_items: Vec<_> = placed.iter().zip(&sized).map(|(p, i)| (p.row, p.rows, i.5 + i.1.margin_h(), i.5 + i.1.margin_h())).collect();
        let own = Edges::of(&s, content.w);
        let min_h = resolve_height(&s, s.min_height, None, own.inner_h()).map(|h| (h - own.inner_h()).max(0.0));
        let mut heights = size_tracks(&rows, &row_items, ch, s.row_gap, ch.is_some());
        let total: f32 = heights.iter().sum::<f32>() + s.row_gap * heights.len().saturating_sub(1) as f32;
        if ch.is_none() {
            if let Some(min) = min_h.filter(|&m| m > total) {
                heights = size_tracks(&rows, &row_items, Some(min), s.row_gap, true);
            }
        }
        let ys = positions(&heights, ch, s.row_gap, s.align_content);
        let mut result = Frame::default();
        for (p, (style, e, x, cell, w, natural)) in placed.iter().zip(sized) {
            let (y, cell_h) = span(&ys, &heights, p.row, p.rows);
            let replaced = nodes[p.node].kind == Kind::Replaced;
            let align = style.align_self.unwrap_or(s.align);
            let auto_ends = style.margin[0].is_none() || style.margin[2].is_none();
            let stretched = align == Align::Stretch && style.height.is_none() && !auto_ends && !replaced;
            let height = if stretched {
                Some(clamp_height(&style, cell_h - e.margin_h(), Some(cell_h), e.inner_h()))
            } else if replaced {
                None
            } else {
                resolve_height(&style, style.height, Some(cell_h), e.inner_h())
            };
            let room = cell_h - height.unwrap_or(natural) - e.margin_h();
            let dy = match (style.margin[0].is_none(), style.margin[2].is_none()) {
                (true, true) => room.max(0.0) / 2.0,
                (true, false) => room.max(0.0),
                (false, true) => 0.0,
                _ => match align {
                    Align::Center => room / 2.0,
                    Align::End => room,
                    _ => 0.0,
                },
            };
            let space = Space { x: content.x + x + e.margin[3], y: content.y + y + e.margin[0] + dy, w, h: height, cw: cell, ch: Some(cell_h) };
            let frame = self.boxed(p.node, space, &mut Floats::default());
            if result.baseline.is_none() {
                result.baseline = frame.baseline.map(|v| space.y - content.y + v);
                result.last_baseline = result.baseline;
            }
        }
        result.h = ys.last().zip(heights.last()).map_or(0.0, |(y, h)| y + h);
        result
    }

    pub fn grid_min_max(&mut self, b: usize) -> (f32, f32) {
        let s: std::rc::Rc<Style> = self.nodes[b].style.clone();
        let mark = self.mark();
        let (placed, cols, _) = self.place(b, None, None, (0.0, 0.0));
        self.rollback(mark);
        let items: Vec<_> = placed
            .iter()
            .map(|p| {
                let (min, max) = self.min_max(p.node);
                (p.col, p.cols, min, max)
            })
            .collect();
        let gaps = s.gap * cols.len().saturating_sub(1) as f32;
        let max: f32 = size_tracks(&cols, &items, None, s.gap, false).iter().sum();
        let mins: Vec<_> = items.iter().map(|&(a, b, min, _)| (a, b, min, min)).collect();
        let min: f32 = size_tracks(&cols, &mins, None, s.gap, false).iter().sum();
        (min + gaps, max + gaps)
    }
}
