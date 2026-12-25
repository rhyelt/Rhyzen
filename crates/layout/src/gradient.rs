//! CSS gradient geometry and colour stop placement.

use crate::display::{Item, Rect};
use rz_css::{Color, Gradient, GradientKind, Len};

pub fn item(g: &Gradient, rect: Rect, radius: [f32; 4], opacity: f32) -> Item {
    let (w, h) = (rect.w, rect.h);
    let mut radial = None;
    let mut line = ((0.0, 0.0), (0.0, 0.0));
    let length = match g.kind {
        GradientKind::Angle(_) | GradientKind::Corner(..) => {
            let (dx, dy) = match g.kind {
                GradientKind::Angle(a) => (a.to_radians().sin(), -a.to_radians().cos()),
                // The line is perpendicular to the diagonal between the other two corners.
                GradientKind::Corner(x, y) => {
                    let n = (w * w + h * h).sqrt().max(f32::EPSILON);
                    (x * h / n, y * w / n)
                }
                GradientKind::Radial { .. } => unreachable!(),
            };
            let length = (w * dx).abs() + (h * dy).abs();
            let (cx, cy) = (w / 2.0, h / 2.0);
            line = ((cx - dx * length / 2.0, cy - dy * length / 2.0), (cx + dx * length / 2.0, cy + dy * length / 2.0));
            length
        }
        GradientKind::Radial { center, circle, radii, side, closest } => {
            let (cx, cy) = (center.0.resolve(w), center.1.resolve(h));
            let pick = |a: f32, b: f32| if closest { a.abs().min(b.abs()) } else { a.abs().max(b.abs()) };
            let (mut rx, mut ry) = match radii {
                Some((x, y)) => (x.resolve(w), y.resolve(h)),
                None => (pick(cx, w - cx), pick(cy, h - cy)),
            };
            if radii.is_none() && circle {
                let r = if side {
                    if closest { rx.min(ry) } else { rx.max(ry) }
                } else {
                    rx.hypot(ry)
                };
                (rx, ry) = (r, r);
            } else if radii.is_none() && !side {
                (rx, ry) = (rx * std::f32::consts::SQRT_2, ry * std::f32::consts::SQRT_2);
            }
            radial = Some(((cx, cy), (rx.max(0.5), ry.max(0.5))));
            rx.max(0.5)
        }
    };
    let faded = |c: Color| Color { a: (f32::from(c.a) * opacity).round() as u8, ..c };
    let stops = place(&g.stops, length.max(f32::EPSILON)).into_iter().map(|(o, c)| (o, faded(c))).collect();
    Item::Gradient { rect, radius, line, radial, stops, repeating: g.repeating }
}

/// Fill in missing stop positions, as offsets along a line of `length` pixels.
pub fn place(stops: &[(Color, Option<Len>)], length: f32) -> Vec<(f32, Color)> {
    let n = stops.len();
    let mut at: Vec<Option<f32>> = stops.iter().map(|s| s.1.map(|l| l.resolve(length) / length)).collect();
    if let Some(first) = at.first_mut() {
        first.get_or_insert(0.0);
    }
    if let Some(last) = at.last_mut() {
        last.get_or_insert(1.0);
    }
    // A stop never comes before an earlier one.
    let mut high = f32::MIN;
    for p in at.iter_mut().flatten() {
        high = high.max(*p);
        *p = high;
    }
    let mut i = 0;
    while i < n {
        if at[i].is_none() {
            let start = at[i - 1].expect("previous is placed");
            let next = (i..n).find(|&j| at[j].is_some()).expect("last is placed");
            let step = (at[next].expect("found") - start) / (next - i + 1) as f32;
            for j in i..next {
                at[j] = Some(start + step * (j - i + 1) as f32);
            }
            i = next;
        }
        i += 1;
    }
    let mut out: Vec<(f32, Color)> = at.iter().zip(stops).map(|(p, s)| (p.expect("placed"), s.0)).collect();
    if out.len() == 1 {
        out.push(out[0]);
    }
    out
}
