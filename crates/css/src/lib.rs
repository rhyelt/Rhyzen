//! CSS engine: `cssparser`, Servo `selectors` and Stylo, run over `rz-dom`.
//!
//! Stylo's computed values are reduced to [`Style`], the subset layout reads,
//! so nothing outside this crate depends on Stylo.

mod convert;
mod dom;
mod engine;
mod grid;
mod images;
mod style;

pub use dom::{Selectors, parse_selector_list, query_all};
mod animation;
mod fontface;
mod hover;
mod timing;
pub use engine::{StyleMap, Styles};

/// Whether pages are told the user prefers a dark colour scheme.
pub static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub use fontface::{FontFace, font_faces};
pub use crate::style::{
    Align, Area, Breadth, Clear, Color, Cursor, Display, FlexDirection, Float, Gradient, GradientKind, Grid, GridLine, ImageLayer, Justify, Len, ListStyle, ObjectFit, Position,
    Shadow, Style, TextAlign, TextTransform, Track, TrackList, VerticalAlign, WhiteSpace,
};

#[cfg(test)]
mod tests;

/// Parse a CSS colour; `None` if it is not one.
pub fn parse_color(text: &str) -> Option<Color> {
    convert::parse_color(text)
}
