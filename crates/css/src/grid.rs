//! Grid properties from computed values.

use crate::convert::len;
use crate::style::{Area, Breadth, Display, Grid, GridLine, Track, TrackList};
use style::properties::ComputedValues;
use style::values::computed::{GridTemplateComponent, ImplicitGridTracks, LengthPercentage};
use style::values::generics::grid::{RepeatCount, TrackBreadth, TrackListValue, TrackSize};

fn breadth(b: &TrackBreadth<LengthPercentage>) -> Breadth {
    match b {
        TrackBreadth::Breadth(lp) => Breadth::Len(len(lp)),
        TrackBreadth::Flex(f) => Breadth::Fr(f.0.max(0.0)),
        TrackBreadth::Auto => Breadth::Auto,
        TrackBreadth::MinContent => Breadth::MinContent,
        TrackBreadth::MaxContent => Breadth::MaxContent,
    }
}

fn track(t: &TrackSize<LengthPercentage>) -> Track {
    match t {
        // A lone `fr` is `minmax(auto, fr)`.
        TrackSize::Breadth(b) => match breadth(b) {
            Breadth::Fr(f) => Track { min: Breadth::Auto, max: Breadth::Fr(f) },
            b => Track { min: b, max: b },
        },
        TrackSize::Minmax(min, max) => Track { min: breadth(min), max: breadth(max) },
        TrackSize::FitContent(b) => Track { min: Breadth::Auto, max: breadth(b) },
    }
}

fn list(component: &GridTemplateComponent) -> TrackList {
    let mut out = TrackList::default();
    let GridTemplateComponent::TrackList(list) = component else { return out };
    for (i, value) in list.values.iter().enumerate() {
        for name in list.line_names.get(i).into_iter().flat_map(|n| n.iter()) {
            out.names.push((name.0.to_string().into(), out.tracks.len()));
        }
        match value {
            TrackListValue::TrackSize(t) => out.tracks.push(track(t)),
            TrackListValue::TrackRepeat(r) => {
                let tracks: Vec<Track> = r.track_sizes.iter().map(track).collect();
                match r.count {
                    RepeatCount::Number(n) => {
                        for _ in 0..n.clamp(0, 1000) {
                            for (j, t) in tracks.iter().enumerate() {
                                for name in r.line_names.get(j).into_iter().flat_map(|n| n.iter()) {
                                    out.names.push((name.0.to_string().into(), out.tracks.len()));
                                }
                                out.tracks.push(*t);
                            }
                        }
                    }
                    RepeatCount::AutoFill => out.auto_repeat = Some((out.tracks.len(), tracks, false)),
                    RepeatCount::AutoFit => out.auto_repeat = Some((out.tracks.len(), tracks, true)),
                }
            }
        }
        if out.tracks.len() > 1000 {
            break;
        }
    }
    for name in list.line_names.get(list.values.len()).into_iter().flat_map(|n| n.iter()) {
        out.names.push((name.0.to_string().into(), out.tracks.len()));
    }
    out
}

fn implicit(tracks: &ImplicitGridTracks) -> Vec<Track> {
    tracks.0.iter().map(track).collect()
}

fn line(l: &style::values::computed::GridLine) -> GridLine {
    let name = l.ident.0.to_string();
    let n = l.line_num;
    match () {
        _ if l.is_span => GridLine::Span(n.max(1) as u32),
        _ if n != 0 => GridLine::Line(n),
        _ if !name.is_empty() => GridLine::Named(name.into()),
        _ => GridLine::Auto,
    }
}

/// `None` when the element is neither a grid container nor explicitly placed.
pub(crate) fn convert(v: &ComputedValues, display: Display) -> Option<Box<Grid>> {
    let p = v.get_position();
    let place = [line(&p.grid_row_start), line(&p.grid_column_start), line(&p.grid_row_end), line(&p.grid_column_end)];
    if display != Display::Grid && place.iter().all(|l| *l == GridLine::Auto) {
        return None;
    }
    use style::values::computed::position::GridTemplateAreas;
    let areas = match &p.grid_template_areas {
        GridTemplateAreas::Areas(a) => a
            .0
            .areas
            .iter()
            .map(|a| Area { name: a.name.to_string().into(), rows: (a.rows.start, a.rows.end), cols: (a.columns.start, a.columns.end) })
            .collect(),
        GridTemplateAreas::None => Vec::new(),
    };
    Some(Box::new(Grid {
        columns: list(&p.grid_template_columns),
        rows: list(&p.grid_template_rows),
        auto_columns: implicit(&p.grid_auto_columns),
        auto_rows: implicit(&p.grid_auto_rows),
        areas,
        column_flow: format!("{:?}", p.grid_auto_flow).to_ascii_uppercase().contains("COLUMN"),
        place,
    }))
}
