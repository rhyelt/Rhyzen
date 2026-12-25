//! `background-image` and `mask-image`: the first `url()` layer of each, and the
//! first linear or radial gradient. Conic gradients are not drawn.

use crate::style::{Color, Gradient, GradientKind, ImageLayer, Len};
use style::properties::ComputedValues;
use style::values::computed::Image;
use style::values::generics::image::GenericImage;

fn url(image: &Image) -> Option<std::sync::Arc<str>> {
    match image {
        GenericImage::Url(u) => u.url().map(|u| u.as_str().into()),
        _ => None,
    }
}

pub(crate) fn background(v: &ComputedValues) -> Option<ImageLayer> {
    let bg = v.get_background();
    let images = bg.slow_clone_background_image();
    let (index, url) = images.0.iter().enumerate().find_map(|(i, image)| Some((i, url(image)?)))?;
    let pick = |len: usize| index % len.max(1);
    let size = bg.slow_clone_background_size();
    let x = bg.slow_clone_background_position_x();
    let y = bg.slow_clone_background_position_y();
    let repeat = bg.slow_clone_background_repeat();
    let mut layer = ImageLayer { url, size: (None, None), fit: 0, position: (Len::ZERO, Len::ZERO), repeat: (true, true) };
    if let Some(p) = x.0.get(pick(x.0.len())) {
        layer.position.0 = crate::convert::len(p);
    }
    if let Some(p) = y.0.get(pick(y.0.len())) {
        layer.position.1 = crate::convert::len(p);
    }
    if let Some(r) = repeat.0.get(pick(repeat.0.len())) {
        layer.repeat = repeats(&format!("{r:?}"));
    }
    if let Some(s) = size.0.get(pick(size.0.len())) {
        apply_size(&mut layer, s);
    }
    Some(layer)
}

pub(crate) fn gradient(v: &ComputedValues, color: &dyn Fn(&style::values::computed::Color) -> Color) -> Option<Gradient> {
    use style::values::computed::image::LineDirection;
    use style::values::generics::image::{Circle, Ellipse, EndingShape, Gradient as G, GradientFlags, GradientItem, ShapeExtent};
    use style::values::specified::position::{HorizontalPositionKeyword as H, VerticalPositionKeyword as V};

    let images = v.get_background().slow_clone_background_image();
    let found = images.0.iter().find_map(|image| match image {
        GenericImage::Gradient(g) => Some(&**g),
        _ => None,
    })?;
    let extent = |e: &ShapeExtent| {
        let side = matches!(e, ShapeExtent::ClosestSide | ShapeExtent::FarthestSide | ShapeExtent::Contain);
        let closest = matches!(e, ShapeExtent::ClosestSide | ShapeExtent::ClosestCorner | ShapeExtent::Contain);
        (side, closest)
    };
    let (kind, items, flags) = match found {
        G::Linear { direction, items, flags, .. } => {
            let kind = match direction {
                LineDirection::Angle(a) => GradientKind::Angle(a.degrees()),
                LineDirection::Horizontal(x) => GradientKind::Angle(if matches!(x, H::Left) { 270.0 } else { 90.0 }),
                LineDirection::Vertical(y) => GradientKind::Angle(if matches!(y, V::Top) { 0.0 } else { 180.0 }),
                LineDirection::Corner(x, y) => GradientKind::Corner(if matches!(x, H::Left) { -1.0 } else { 1.0 }, if matches!(y, V::Top) { -1.0 } else { 1.0 }),
            };
            (kind, items, flags)
        }
        G::Radial { shape, position, items, flags, .. } => {
            let center = (crate::convert::len(&position.horizontal), crate::convert::len(&position.vertical));
            let (circle, radii, (side, closest)) = match shape {
                EndingShape::Circle(Circle::Radius(r)) => (true, Some((Len::px(r.0.px()), Len::px(r.0.px()))), (false, false)),
                EndingShape::Circle(Circle::Extent(e)) => (true, None, extent(e)),
                EndingShape::Ellipse(Ellipse::Radii(x, y)) => (false, Some((crate::convert::len(&x.0), crate::convert::len(&y.0))), (false, false)),
                EndingShape::Ellipse(Ellipse::Extent(e)) => (false, None, extent(e)),
            };
            (GradientKind::Radial { center, circle, radii, side, closest }, items, flags)
        }
        G::Conic { .. } => return None,
    };
    // Interpolation hints are ignored.
    let stops: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            GradientItem::SimpleColorStop(c) => Some((color(c), None)),
            GradientItem::ComplexColorStop { color: c, position } => Some((color(c), Some(crate::convert::len(position)))),
            GradientItem::InterpolationHint(_) => None,
        })
        .collect();
    (!stops.is_empty()).then(|| Gradient { kind, stops, repeating: flags.contains(GradientFlags::REPEATING) })
}

pub(crate) fn mask(v: &ComputedValues) -> Option<ImageLayer> {
    let svg = v.get_svg();
    let images = svg.slow_clone_mask_image();
    let url = images.0.iter().find_map(url)?;
    let mut layer = ImageLayer { url, size: (None, None), fit: 0, position: (Len::ZERO, Len::ZERO), repeat: (true, true) };
    if let Some(s) = svg.slow_clone_mask_size().0.first() {
        apply_size(&mut layer, s);
    }
    if let Some(p) = svg.slow_clone_mask_position_x().0.first() {
        layer.position.0 = crate::convert::len(p);
    }
    if let Some(p) = svg.slow_clone_mask_position_y().0.first() {
        layer.position.1 = crate::convert::len(p);
    }
    if let Some(r) = svg.slow_clone_mask_repeat().0.first() {
        layer.repeat = repeats(&format!("{r:?}"));
    }
    Some(layer)
}

fn repeats(debug: &str) -> (bool, bool) {
    // `BackgroundRepeat(x, y)` of keywords.
    let mut words = debug.split(['(', ',', ')']).map(str::trim).filter(|w| w.ends_with("Repeat") || w.ends_with("Space") || w.ends_with("Round")).filter(|w| *w != "BackgroundRepeat");
    let x = words.next().unwrap_or("Repeat");
    let y = words.next().unwrap_or(x);
    (x != "NoRepeat", y != "NoRepeat")
}

fn apply_size(layer: &mut ImageLayer, size: &style::values::computed::background::BackgroundSize) {
    use style::values::generics::background::BackgroundSize as Size;
    use style::values::generics::length::GenericLengthPercentageOrAuto as Auto;
    match size {
        Size::Cover => layer.fit = 1,
        Size::Contain => layer.fit = -1,
        Size::ExplicitSize { width, height } => {
            let side = |v: &_| match v {
                Auto::LengthPercentage(lp) => {
                    let lp: &style::values::computed::NonNegativeLengthPercentage = lp;
                    Some(crate::convert::len(&lp.0))
                }
                Auto::Auto => None,
            };
            layer.size = (side(width), side(height));
        }
    }
}
