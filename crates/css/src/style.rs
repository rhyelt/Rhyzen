//! The computed values layout consumes.

use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }
}

/// A length that may depend on the containing block: `px + pct% of base`.
/// `calc()` sums reduce to this form at computed-value time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Len {
    pub px: f32,
    pub pct: f32,
}

impl Len {
    pub const ZERO: Len = Len { px: 0.0, pct: 0.0 };
    pub const fn px(px: f32) -> Len {
        Len { px, pct: 0.0 }
    }
    pub fn resolve(self, base: f32) -> f32 {
        self.px + self.pct * base / 100.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display { None, Block, FlowRoot, Inline, InlineBlock, ListItem, Flex, Grid, Table, TableRowGroup, TableRow, TableCell, TableCaption, Contents }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
    Justify,
    /// `<center>` and `align=center`: also centres block children.
    BlockCenter,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace { Normal, NoWrap, Pre, PreWrap, PreLine }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection { Row, Column, RowReverse, ColumnReverse }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify { Start, Center, End, SpaceBetween, SpaceAround, SpaceEvenly, Stretch }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align { Stretch, Start, Center, End, Baseline }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListStyle { None, Disc, Circle, Square, Decimal, LowerAlpha, UpperAlpha, LowerRoman, UpperRoman }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position { Static, Relative, Absolute, Fixed, Sticky }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float { None, Left, Right }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clear { None, Left, Right, Both }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
    Sub,
    Super,
    TextTop,
    TextBottom,
    /// Raise above the baseline.
    Offset(Len),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform { None, Uppercase, Lowercase, Capitalize }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFit { Fill, Contain, Cover, None, ScaleDown }

/// One side of a grid track's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Breadth { Len(Len), Fr(f32), Auto, MinContent, MaxContent }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub min: Breadth,
    pub max: Breadth,
}

impl Track {
    pub const AUTO: Track = Track { min: Breadth::Auto, max: Breadth::Auto };
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackList {
    pub tracks: Vec<Track>,
    /// `repeat(auto-fill | auto-fit, ..)`: index where it goes, its tracks, and whether it is `auto-fit`.
    pub auto_repeat: Option<(usize, Vec<Track>, bool)>,
    /// Named lines as (name, index of the line in `tracks`).
    pub names: Vec<(Box<str>, usize)>,
}

/// One end of a grid item's placement.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    /// 1-based; negative counts from the end.
    Line(i32),
    Span(u32),
    Named(Box<str>),
}

/// `grid-template-areas`: name, then row and column ranges as line numbers from 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    pub name: Box<str>,
    pub rows: (u32, u32),
    pub cols: (u32, u32),
}

/// Grid container and item properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grid {
    pub columns: TrackList,
    pub rows: TrackList,
    pub auto_columns: Vec<Track>,
    pub auto_rows: Vec<Track>,
    pub areas: Vec<Area>,
    pub column_flow: bool,
    /// row-start, column-start, row-end, column-end.
    pub place: [GridLine; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

/// A `background-image` or `mask-image` layer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageLayer {
    pub url: Arc<str>,
    /// `None` is `auto`.
    pub size: (Option<Len>, Option<Len>),
    /// -1 contain, 1 cover, 0 use `size`.
    pub fit: i8,
    pub position: (Len, Len),
    pub repeat: (bool, bool),
}

/// The `cursor` values the browser distinguishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Auto,
    Default,
    Pointer,
    Text,
    NotAllowed,
    Grab,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientKind {
    /// Direction in CSS degrees: 0 is up, 90 is right.
    Angle(f32),
    /// `to <corner>`: -1 or 1 on each axis.
    Corner(f32, f32),
    Radial {
        center: (Len, Len),
        circle: bool,
        /// Explicit radii; `None` uses `extent`.
        radii: Option<(Len, Len)>,
        /// Reach to the side rather than the corner, and the closest one rather than the farthest.
        side: bool,
        closest: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub kind: GradientKind,
    pub stops: Vec<(Color, Option<Len>)>,
    pub repeating: bool,
}

/// Computed values. Box edges are ordered top, right, bottom, left.
#[derive(Clone, Debug)]
pub struct Style {
    // Inherited.
    pub color: Color,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub monospace: bool,
    pub serif: bool,
    /// Named font families, lower case, in order of preference.
    pub families: Arc<[Box<str>]>,
    /// Multiple of font size.
    pub line_height: f32,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    pub list_style: ListStyle,
    pub list_inside: bool,
    pub visible: bool,
    pub text_transform: TextTransform,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub text_indent: Len,
    pub border_spacing: (f32, f32),
    pub border_collapse: bool,
    /// Break inside words when nothing else fits.
    pub break_words: bool,
    // Not inherited.
    pub display: Display,
    /// An `inline-*` display: laid out inside as `display`, placed like a word.
    pub inline_level: bool,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub vertical_align: VerticalAlign,
    pub underline: bool,
    pub line_through: bool,
    pub background: Color,
    pub background_image: Option<ImageLayer>,
    pub mask_image: Option<ImageLayer>,
    pub gradient: Option<Arc<Gradient>>,
    pub cursor: Cursor,
    pub object_fit: ObjectFit,
    pub shadows: Vec<Shadow>,
    /// `None` is `auto`.
    pub margin: [Option<Len>; 4],
    pub padding: [Len; 4],
    pub border_width: [f32; 4],
    pub border_color: [Color; 4],
    /// Dashed or dotted sides.
    pub border_dash: [u8; 4],
    /// Top-left, top-right, bottom-right, bottom-left.
    pub radius: [Len; 4],
    pub width: Option<Len>,
    pub height: Option<Len>,
    pub min_width: Option<Len>,
    pub max_width: Option<Len>,
    pub min_height: Option<Len>,
    pub max_height: Option<Len>,
    pub inset: [Option<Len>; 4],
    pub translate: (Len, Len),
    /// Clockwise rotation in radians and scale factors, about the centre.
    pub rotate: f32,
    pub scale: (f32, f32),
    pub border_box: bool,
    pub overflow_hidden: bool,
    /// `overflow-y` is `auto` or `scroll`.
    pub scrolls: bool,
    /// `table-layout: fixed`: column widths ignore the cells' content.
    pub table_fixed: bool,
    pub flex_direction: FlexDirection,
    pub flex_wrap: bool,
    pub justify: Justify,
    pub align: Align,
    pub align_self: Option<Align>,
    pub justify_items: Align,
    pub justify_self: Option<Align>,
    pub align_content: Justify,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Option<Len>,
    pub order: i32,
    /// Column gap, then row gap.
    pub gap: f32,
    pub row_gap: f32,
    pub grid: Option<Box<Grid>>,
    /// Text and style of the `::before` and `::after` boxes.
    pub before: Option<Box<(String, Arc<Style>)>>,
    pub after: Option<Box<(String, Arc<Style>)>>,
}

impl Style {
    pub fn initial() -> Style {
        Style {
            color: Color::BLACK,
            font_size: 16.0,
            bold: false,
            italic: false,
            monospace: false,
            serif: true,
            families: Arc::from([]),
            line_height: 1.2,
            text_align: TextAlign::Left,
            white_space: WhiteSpace::Normal,
            list_style: ListStyle::Disc,
            list_inside: false,
            visible: true,
            text_transform: TextTransform::None,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_indent: Len::ZERO,
            border_spacing: (0.0, 0.0),
            border_collapse: false,
            break_words: false,
            display: Display::Inline,
            inline_level: false,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            z_index: None,
            opacity: 1.0,
            vertical_align: VerticalAlign::Baseline,
            underline: false,
            line_through: false,
            background: Color::TRANSPARENT,
            background_image: None,
            gradient: None,
            cursor: Cursor::Auto,
            mask_image: None,
            object_fit: ObjectFit::Fill,
            shadows: Vec::new(),
            margin: [Some(Len::ZERO); 4],
            padding: [Len::ZERO; 4],
            border_width: [0.0; 4],
            border_color: [Color::BLACK; 4],
            border_dash: [0; 4],
            radius: [Len::ZERO; 4],
            width: None,
            height: None,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            inset: [None; 4],
            translate: (Len::ZERO, Len::ZERO),
            rotate: 0.0,
            scale: (1.0, 1.0),
            border_box: false,
            overflow_hidden: false,
            scrolls: false,
            table_fixed: false,
            flex_direction: FlexDirection::Row,
            flex_wrap: false,
            justify: Justify::Start,
            align: Align::Stretch,
            align_self: None,
            justify_items: Align::Stretch,
            justify_self: None,
            align_content: Justify::Stretch,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: None,
            order: 0,
            gap: 0.0,
            row_gap: 0.0,
            grid: None,
            before: None,
            after: None,
        }
    }

    /// The style of a text node or anonymous box: inherited properties only.
    pub fn text_of(parent: &Style) -> Style {
        Style {
            color: parent.color,
            font_size: parent.font_size,
            bold: parent.bold,
            italic: parent.italic,
            monospace: parent.monospace,
            serif: parent.serif,
            families: parent.families.clone(),
            cursor: parent.cursor,
            line_height: parent.line_height,
            text_align: parent.text_align,
            white_space: parent.white_space,
            list_style: parent.list_style,
            list_inside: parent.list_inside,
            visible: parent.visible,
            text_transform: parent.text_transform,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            text_indent: parent.text_indent,
            border_spacing: parent.border_spacing,
            border_collapse: parent.border_collapse,
            break_words: parent.break_words,
            underline: parent.underline,
            line_through: parent.line_through,
            opacity: parent.opacity,
            vertical_align: parent.vertical_align,
            ..Style::initial()
        }
    }
}
