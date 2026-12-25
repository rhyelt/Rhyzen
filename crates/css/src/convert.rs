//! Stylo `ComputedValues` to [`Style`].

use crate::style::*;
use style::color::ColorSpace;
use style::properties::ComputedValues;
use style::values::computed::{CSSPixelLength, LengthPercentage};
use style::values::generics::length::{GenericMargin, GenericMaxSize, GenericSize};
use style::values::generics::position::GenericInset;
use style::values::specified::align::AlignFlags;

/// Reduce a `<length-percentage>` to `px + pct`. Sampled at two large bases
/// because non-negative `calc()` results are clamped at small ones.
pub(crate) fn len(lp: &LengthPercentage) -> Len {
    let at = |base: f32| lp.resolve(CSSPixelLength::new(base)).px();
    let (lo, hi) = (at(10_000.0), at(20_000.0));
    Len { px: 2.0 * lo - hi, pct: (hi - lo) / 100.0 }
}

fn color(values: &ComputedValues, c: &style::values::computed::Color) -> Color {
    let srgb = values.resolve_color(c).to_color_space(ColorSpace::Srgb);
    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let [r, g, b, _] = *srgb.raw_components();
    Color { r: byte(r), g: byte(g), b: byte(b), a: byte(srgb.alpha) }
}

pub(crate) fn convert(v: &ComputedValues, parent: &Style) -> Style {
    let mut s = Style::initial();
    display(v, &mut s);
    text(v, parent, &mut s);
    boxes(v, &mut s);
    paint(v, parent, &mut s);
    flex(v, &mut s);
    s.grid = crate::grid::convert(v, s.display);
    // A 1px absolute box is the usual way to keep text for screen readers only.
    let tiny = |l: Option<crate::style::Len>| l.is_some_and(|l| l.pct == 0.0 && l.px <= 1.0);
    if matches!(s.position, Position::Absolute | Position::Fixed) && tiny(s.width) && tiny(s.height) {
        s.opacity = 0.0;
    }
    // A mask hides whatever falls outside its shape, so the text of an icon box
    // is not meant to be read.
    if s.mask_image.is_some() {
        s.color.a = 0;
    }
    s
}

fn display(v: &ComputedValues, s: &mut Style) {
    use style::values::specified::box_::Display as D;
    let boxed = v.get_box();
    let display = boxed.slow_clone_display();
    (s.display, s.inline_level) = match display {
        d if d.is_none() => (Display::None, false),
        d if d.is_contents() => (Display::Contents, false),
        d if d.is_list_item() => (Display::ListItem, false),
        D::Inline => (Display::Inline, false),
        D::InlineBlock => (Display::InlineBlock, true),
        D::InlineFlex => (Display::Flex, true),
        D::InlineGrid => (Display::Grid, true),
        D::InlineTable => (Display::Table, true),
        D::Flex => (Display::Flex, false),
        D::Grid => (Display::Grid, false),
        D::Table => (Display::Table, false),
        D::TableRowGroup | D::TableHeaderGroup | D::TableFooterGroup => (Display::TableRowGroup, false),
        D::TableRow => (Display::TableRow, false),
        D::TableCell => (Display::TableCell, false),
        D::TableCaption => (Display::TableCaption, false),
        D::TableColumn | D::TableColumnGroup => (Display::None, false),
        d if format!("{d:?}").contains("FlowRoot") => (Display::FlowRoot, false),
        _ => (Display::Block, false),
    };
    {
        use style::computed_values::position::T as P;
        s.position = match boxed.slow_clone_position() {
            P::Relative => Position::Relative,
            P::Absolute => Position::Absolute,
            P::Fixed => Position::Fixed,
            P::Sticky => Position::Sticky,
            _ => Position::Static,
        };
    }
    {
        let float = format!("{:?}", boxed.slow_clone_float());
        s.float = match () {
            _ if float.contains("Left") || float.contains("InlineStart") => Float::Left,
            _ if float.contains("Right") || float.contains("InlineEnd") => Float::Right,
            _ => Float::None,
        };
        let clear = format!("{:?}", boxed.slow_clone_clear());
        s.clear = match () {
            _ if clear.contains("Both") => Clear::Both,
            _ if clear.contains("Left") || clear.contains("InlineStart") => Clear::Left,
            _ if clear.contains("Right") || clear.contains("InlineEnd") => Clear::Right,
            _ => Clear::None,
        };
    }
    // Floated and out-of-flow boxes are blocks.
    if s.float != Float::None || matches!(s.position, Position::Absolute | Position::Fixed) {
        if matches!(s.display, Display::Inline | Display::InlineBlock) {
            s.display = Display::Block;
        }
        s.inline_level = false;
    }
    let z = v.get_position().slow_clone_z_index();
    s.z_index = (!z.is_auto()).then(|| z.integer_or(0));
}

fn text(v: &ComputedValues, parent: &Style, s: &mut Style) {
    let font = v.get_font();
    let text = v.get_inherited_text();
    s.color = {
        let c = text.slow_clone_color().to_color_space(ColorSpace::Srgb);
        let byte = |x: f32| (x * 255.0).round().clamp(0.0, 255.0) as u8;
        let [r, g, b, _] = *c.raw_components();
        Color { r: byte(r), g: byte(g), b: byte(b), a: byte(c.alpha) }
    };
    s.font_size = font.slow_clone_font_size().computed_size().px();
    s.bold = font.slow_clone_font_weight().value() >= 600.0;
    s.italic = font.slow_clone_font_style() != style::values::computed::font::FontStyle::NORMAL;
    {
        use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
        (s.monospace, s.serif) = (false, true);
        s.families = font
            .slow_clone_font_family()
            .families
            .iter()
            .filter_map(|f| match f {
                SingleFontFamily::FamilyName(name) => Some(name.name.to_string().to_ascii_lowercase().into()),
                _ => None,
            })
            .collect::<Vec<Box<str>>>()
            .into();
        for family in font.slow_clone_font_family().families.iter() {
            let (mono, serif) = match family {
                SingleFontFamily::Generic(GenericFontFamily::Monospace) => (true, false),
                SingleFontFamily::Generic(GenericFontFamily::Serif) => (false, true),
                SingleFontFamily::Generic(GenericFontFamily::SansSerif | GenericFontFamily::SystemUi) => (false, false),
                SingleFontFamily::FamilyName(name) => match &*name.name.to_ascii_lowercase() {
                    "courier" | "courier new" | "consolas" | "menlo" | "monaco" => (true, false),
                    "times" | "times new roman" | "georgia" => (false, true),
                    "arial" | "helvetica" | "verdana" | "tahoma" | "segoe ui" | "roboto" | "-apple-system" => (false, false),
                    _ => continue,
                },
                _ => continue,
            };
            (s.monospace, s.serif) = (mono, serif);
            break;
        }
    }
    {
        use style::values::computed::font::LineHeight as L;
        s.line_height = match font.slow_clone_line_height() {
            L::Normal => 1.2,
            L::Number(n) => n.0,
            L::Length(l) => l.0.px() / s.font_size.max(1.0),
        };
    }
    {
        use style::computed_values::text_align::T as A;
        s.text_align = match text.slow_clone_text_align() {
            A::MozCenter => TextAlign::BlockCenter,
            A::Center => TextAlign::Center,
            A::Right | A::End | A::MozRight => TextAlign::Right,
            A::Justify => TextAlign::Justify,
            _ => TextAlign::Left,
        };
    }
    {
        use style::computed_values::text_wrap_mode::T as Wrap;
        use style::computed_values::white_space_collapse::T as Collapse;
        let wraps = text.slow_clone_text_wrap_mode() == Wrap::Wrap;
        s.white_space = match (text.slow_clone_white_space_collapse(), wraps) {
            (Collapse::Collapse, true) => WhiteSpace::Normal,
            (Collapse::Collapse, false) => WhiteSpace::NoWrap,
            (Collapse::PreserveBreaks, _) => WhiteSpace::PreLine,
            (_, false) => WhiteSpace::Pre,
            (_, true) => WhiteSpace::PreWrap,
        };
    }
    {
        let t = format!("{:?}", text.slow_clone_text_transform()).to_ascii_uppercase();
        s.text_transform = match () {
            _ if t.contains("UPPERCASE") => TextTransform::Uppercase,
            _ if t.contains("LOWERCASE") => TextTransform::Lowercase,
            _ if t.contains("CAPITALIZE") => TextTransform::Capitalize,
            _ => TextTransform::None,
        };
    }
    s.letter_spacing = len(&text.slow_clone_letter_spacing().0).resolve(s.font_size);
    s.word_spacing = len(&text.slow_clone_word_spacing()).resolve(s.font_size);
    s.text_indent = len(&text.slow_clone_text_indent().length);
    s.break_words = !format!("{:?}{:?}", text.slow_clone_overflow_wrap(), text.slow_clone_word_break()).eq("NormalNormal");
    {
        let list = v.get_list();
        let kind = format!("{:?}", list.slow_clone_list_style_type()).to_ascii_lowercase();
        s.list_style = [
            ("none", ListStyle::None),
            ("circle", ListStyle::Circle),
            ("square", ListStyle::Square),
            ("decimal", ListStyle::Decimal),
            ("loweralpha", ListStyle::LowerAlpha),
            ("lower-alpha", ListStyle::LowerAlpha),
            ("lower-latin", ListStyle::LowerAlpha),
            ("upper-alpha", ListStyle::UpperAlpha),
            ("upper-latin", ListStyle::UpperAlpha),
            ("lower-roman", ListStyle::LowerRoman),
            ("upper-roman", ListStyle::UpperRoman),
        ]
        .into_iter()
        .find(|(k, _)| kind.contains(k))
        .map_or(ListStyle::Disc, |(_, v)| v);
        s.list_inside = format!("{:?}", list.slow_clone_list_style_position()).contains("Inside");
    }
    s.visible = v.get_inherited_box().slow_clone_visibility() == style::computed_values::visibility::T::Visible;
    s.opacity = parent.opacity * v.get_effects().slow_clone_opacity().clamp(0.0, 1.0);
    // Decorations propagate to descendants although the property doesn't inherit.
    let line = v.get_text().slow_clone_text_decoration_line();
    use style::values::computed::TextDecorationLine as Line;
    s.underline = parent.underline || line.contains(Line::UNDERLINE);
    s.line_through = parent.line_through || line.contains(Line::LINE_THROUGH);
    {
        let table = v.get_inherited_table();
        let spacing = table.slow_clone_border_spacing();
        s.border_spacing = (spacing.0.width.0.px(), spacing.0.height.0.px());
        s.border_collapse = format!("{:?}", table.slow_clone_border_collapse()).contains("Collapse");
    }
    {
        use style::values::generics::box_::{BaselineShift, BaselineShiftKeyword};
        let align = format!("{:?}", v.get_box().slow_clone_alignment_baseline());
        s.vertical_align = match v.get_box().slow_clone_baseline_shift() {
            BaselineShift::Keyword(BaselineShiftKeyword::Sub) => VerticalAlign::Sub,
            BaselineShift::Keyword(BaselineShiftKeyword::Super) => VerticalAlign::Super,
            BaselineShift::Keyword(BaselineShiftKeyword::Top) => VerticalAlign::Top,
            BaselineShift::Keyword(BaselineShiftKeyword::Bottom) => VerticalAlign::Bottom,
            BaselineShift::Keyword(BaselineShiftKeyword::Center) => VerticalAlign::Middle,
            BaselineShift::Length(l) if len(&l) != Len::ZERO => VerticalAlign::Offset(len(&l)),
            _ if align.contains("Middle") => VerticalAlign::Middle,
            _ if align.contains("TextTop") => VerticalAlign::TextTop,
            _ if align.contains("TextBottom") => VerticalAlign::TextBottom,
            _ => VerticalAlign::Baseline,
        };
    }
}

fn size(v: &style::values::computed::Size) -> Option<Len> {
    match v {
        GenericSize::LengthPercentage(lp) => Some(len(&lp.0)),
        _ => None,
    }
}

fn max_size(v: &style::values::computed::MaxSize) -> Option<Len> {
    match v {
        GenericMaxSize::LengthPercentage(lp) => Some(len(&lp.0)),
        _ => None,
    }
}

fn boxes(v: &ComputedValues, s: &mut Style) {
    let pos = v.get_position();
    let margin = v.get_margin();
    s.margin = [&margin.margin_top, &margin.margin_right, &margin.margin_bottom, &margin.margin_left].map(|m| match m {
        GenericMargin::LengthPercentage(lp) => Some(len(lp)),
        GenericMargin::Auto => None,
        _ => Some(Len::ZERO),
    });
    let padding = v.get_padding();
    s.padding = [&padding.padding_top, &padding.padding_right, &padding.padding_bottom, &padding.padding_left].map(|p| len(&p.0));

    let border = v.get_border();
    let styles = [border.border_top_style, border.border_right_style, border.border_bottom_style, border.border_left_style];
    let widths = [&border.border_top_width, &border.border_right_width, &border.border_bottom_width, &border.border_left_width];
    for i in 0..4 {
        s.border_width[i] = if styles[i].none_or_hidden() { 0.0 } else { widths[i].0.to_f32_px() };
        let name = format!("{:?}", styles[i]);
        s.border_dash[i] = match () {
            _ if name.contains("Dashed") => 1,
            _ if name.contains("Dotted") => 2,
            _ => 0,
        };
    }
    s.border_color = [&border.border_top_color, &border.border_right_color, &border.border_bottom_color, &border.border_left_color]
        .map(|c| color(v, c));
    s.radius = [
        &border.border_top_left_radius,
        &border.border_top_right_radius,
        &border.border_bottom_right_radius,
        &border.border_bottom_left_radius,
    ]
    .map(|r| len(&r.0.width.0));

    s.width = size(&pos.width);
    s.height = size(&pos.height);
    s.min_width = size(&pos.min_width);
    s.min_height = size(&pos.min_height);
    s.max_width = max_size(&pos.max_width);
    s.max_height = max_size(&pos.max_height);
    s.inset = [&pos.top, &pos.right, &pos.bottom, &pos.left].map(|i| match i {
        GenericInset::LengthPercentage(lp) => Some(len(lp)),
        _ => None,
    });
    s.border_box = pos.box_sizing == style::computed_values::box_sizing::T::BorderBox;
    let boxed = v.get_box();
    use style::values::computed::Overflow;
    s.table_fixed = v.get_table().slow_clone_table_layout() == style::computed_values::table_layout::T::Fixed;
    s.scrolls = matches!(boxed.slow_clone_overflow_y(), Overflow::Auto | Overflow::Scroll);
    s.overflow_hidden = boxed.slow_clone_overflow_x() != Overflow::Visible || boxed.slow_clone_overflow_y() != Overflow::Visible;
    {
        use style::values::generics::transform::{GenericRotate, GenericScale, GenericTransformOperation as Op, GenericTranslate};
        (s.rotate, s.scale) = (0.0, (1.0, 1.0));
        if let GenericRotate::Rotate(angle) = boxed.slow_clone_rotate() {
            s.rotate = angle.radians();
        }
        if let GenericScale::Scale(x, y, _) = boxed.slow_clone_scale() {
            s.scale = (x, y);
        }
        if let GenericTranslate::Translate(x, y, _) = boxed.slow_clone_translate() {
            s.translate = (len(&x), len(&y));
        }
        for op in boxed.slow_clone_transform().0.iter() {
            let (x, y) = match op {
                Op::Translate(x, y) | Op::Translate3D(x, y, _) => (len(x), len(y)),
                Op::TranslateX(x) => (len(x), Len::ZERO),
                Op::TranslateY(y) => (Len::ZERO, len(y)),
                Op::Rotate(angle) | Op::RotateZ(angle) => {
                    s.rotate += angle.radians();
                    continue;
                }
                Op::Scale(x, y) | Op::Scale3D(x, y, _) => {
                    s.scale = (s.scale.0 * x, s.scale.1 * y);
                    continue;
                }
                Op::ScaleX(x) => {
                    s.scale.0 *= x;
                    continue;
                }
                Op::ScaleY(y) => {
                    s.scale.1 *= y;
                    continue;
                }
                _ => continue,
            };
            s.translate.0 = Len { px: s.translate.0.px + x.px, pct: s.translate.0.pct + x.pct };
            s.translate.1 = Len { px: s.translate.1.px + y.px, pct: s.translate.1.pct + y.pct };
        }
    }
}

fn paint(v: &ComputedValues, parent: &Style, s: &mut Style) {
    let bg = v.get_background();
    s.background = color(v, &bg.slow_clone_background_color());
    s.background_image = crate::images::background(v);
    s.mask_image = crate::images::mask(v);
    s.cursor = {
        use crate::style::Cursor;
        use style::values::specified::ui::CursorKind as K;
        match v.get_inherited_ui().slow_clone_cursor().keyword {
            K::Auto => Cursor::Auto,
            K::Pointer => Cursor::Pointer,
            K::Text => Cursor::Text,
            K::NotAllowed => Cursor::NotAllowed,
            K::Grab | K::Grabbing => Cursor::Grab,
            _ => Cursor::Default,
        }
    };
    s.gradient = crate::images::gradient(v, &|c| color(v, c)).map(std::sync::Arc::new);
    s.shadows = v
        .get_effects()
        .slow_clone_box_shadow()
        .0
        .iter()
        .map(|b| Shadow {
            dx: b.base.horizontal.px(),
            dy: b.base.vertical.px(),
            blur: b.base.blur.0.px(),
            spread: b.spread.px(),
            color: color(v, &b.base.color),
            inset: b.inset,
        })
        .collect();
    let fit = format!("{:?}", v.get_position().slow_clone_object_fit());
    s.object_fit = match () {
        _ if fit.contains("Contain") => ObjectFit::Contain,
        _ if fit.contains("Cover") => ObjectFit::Cover,
        _ if fit.contains("ScaleDown") => ObjectFit::ScaleDown,
        _ if fit.contains("None") => ObjectFit::None,
        _ => ObjectFit::Fill,
    };
    let _ = parent;
}

fn alignment(flags: AlignFlags) -> Option<Align> {
    Some(match flags.value() {
        AlignFlags::CENTER => Align::Center,
        AlignFlags::FLEX_START | AlignFlags::START | AlignFlags::SELF_START | AlignFlags::LEFT => Align::Start,
        AlignFlags::FLEX_END | AlignFlags::END | AlignFlags::SELF_END | AlignFlags::RIGHT => Align::End,
        AlignFlags::BASELINE | AlignFlags::LAST_BASELINE => Align::Baseline,
        AlignFlags::STRETCH => Align::Stretch,
        _ => return None,
    })
}

fn distribution(flags: AlignFlags, default: Justify) -> Justify {
    match flags.value() {
        AlignFlags::CENTER => Justify::Center,
        AlignFlags::FLEX_END | AlignFlags::END | AlignFlags::RIGHT => Justify::End,
        AlignFlags::FLEX_START | AlignFlags::START | AlignFlags::LEFT => Justify::Start,
        AlignFlags::SPACE_BETWEEN => Justify::SpaceBetween,
        AlignFlags::SPACE_AROUND => Justify::SpaceAround,
        AlignFlags::SPACE_EVENLY => Justify::SpaceEvenly,
        AlignFlags::STRETCH => Justify::Stretch,
        _ => default,
    }
}

fn flex(v: &ComputedValues, s: &mut Style) {
    let pos = v.get_position();
    {
        use style::computed_values::flex_direction::T as Dir;
        s.flex_direction = match pos.flex_direction {
            Dir::Row => FlexDirection::Row,
            Dir::RowReverse => FlexDirection::RowReverse,
            Dir::Column => FlexDirection::Column,
            Dir::ColumnReverse => FlexDirection::ColumnReverse,
        };
    }
    s.flex_wrap = format!("{:?}", pos.flex_wrap).to_ascii_uppercase().contains("WRAP") && !format!("{:?}", pos.flex_wrap).to_ascii_uppercase().contains("NOWRAP");
    s.flex_grow = pos.flex_grow.0;
    s.flex_shrink = pos.flex_shrink.0;
    s.flex_basis = match &pos.flex_basis {
        style::values::generics::flex::FlexBasis::Size(sz) => size(sz),
        _ => None,
    };
    s.order = pos.order;
    s.justify = distribution(pos.justify_content.primary(), Justify::Start);
    s.align_content = distribution(pos.align_content.primary(), Justify::Stretch);
    s.align = alignment(pos.align_items.0).unwrap_or(Align::Stretch);
    s.align_self = alignment(pos.align_self.0);
    s.justify_items = alignment((pos.justify_items.computed.0).0).unwrap_or(Align::Stretch);
    s.justify_self = alignment(pos.justify_self.0);
    let gap = |g: &style::values::computed::length::NonNegativeLengthPercentageOrNormal| match g {
        style::values::generics::length::LengthPercentageOrNormal::LengthPercentage(lp) => len(&lp.0).px,
        _ => 0.0,
    };
    s.gap = gap(&pos.column_gap);
    s.row_gap = gap(&pos.row_gap);
}

pub(crate) fn parse_color(text: &str) -> Option<Color> {
    use style::context::QuirksMode;
    use style::parser::{Parse, ParserContext};
    use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
    let url = UrlExtraData::from(url::Url::parse("about:blank").ok()?);
    let context = ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Style),
        style_traits::ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = cssparser::Parser::new(text);
    let specified = style::values::specified::Color::parse(&context, &mut parser).ok()?;
    let computed = specified.to_computed_color(None).ok()?;
    let srgb = computed.as_absolute()?.to_color_space(ColorSpace::Srgb);
    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let [r, g, b, _] = *srgb.raw_components();
    Some(Color { r: byte(r), g: byte(g), b: byte(b), a: byte(srgb.alpha) })
}
