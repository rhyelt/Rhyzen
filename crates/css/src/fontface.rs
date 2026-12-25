//! `@font-face` rules, read straight from the stylesheet text.
//! Conditions around a rule (`@media`, `@supports`) are not evaluated.

use cssparser::{Delimiter, ParseError, Parser, Token};
use url::Url;

const MAX_FACES: usize = 512;

#[derive(Debug, PartialEq)]
pub struct FontFace {
    /// Lower case.
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    /// `unicode-range`; empty means every character.
    pub ranges: Vec<(u32, u32)>,
    /// Usable sources, in the order given.
    pub urls: Vec<Url>,
}

pub fn font_faces(css: &str, base: Option<&Url>) -> Vec<FontFace> {
    let mut out = Vec::new();
    if css.contains("font-face") {
        scan(&mut Parser::new(css), base, &mut out, 0);
    }
    out
}

fn scan(input: &mut Parser, base: Option<&Url>, out: &mut Vec<FontFace>, depth: u8) {
    let mut at_face = false;
    while let Ok(token) = input.next().cloned() {
        match token {
            Token::AtKeyword(name) => at_face = name.eq_ignore_ascii_case("font-face"),
            Token::CurlyBracketBlock if depth < 8 && out.len() < MAX_FACES => {
                let face = std::mem::take(&mut at_face);
                let _ = input.parse_nested_block(|block| -> Result<(), ParseError<()>> {
                    if face {
                        out.extend(rule(block, base));
                    } else {
                        scan(block, base, out, depth + 1);
                    }
                    Ok(())
                });
            }
            Token::Semicolon => at_face = false,
            _ => {}
        }
    }
}

fn rule(input: &mut Parser, base: Option<&Url>) -> Option<FontFace> {
    let mut face = FontFace { family: String::new(), bold: false, italic: false, ranges: Vec::new(), urls: Vec::new() };
    while !input.is_exhausted() {
        let _ = input.parse_until_after(Delimiter::Semicolon, |d| -> Result<(), ParseError<()>> {
            let name = d.expect_ident()?.to_ascii_lowercase();
            d.expect_colon()?;
            d.skip_whitespace();
            let start = d.position();
            while d.next().is_ok() {}
            let value = d.slice_from(start).trim().trim_end_matches(';').trim();
            match &*name {
                "font-family" => face.family = value.trim_matches(['"', '\'']).to_ascii_lowercase(),
                "font-weight" => {
                    // A range such as `100 900` covers bold as well; it counts as regular.
                    let first = value.split_ascii_whitespace().next().unwrap_or("");
                    face.bold = first == "bold" || first.parse::<f32>().is_ok_and(|w| w >= 600.0);
                }
                "font-style" => face.italic = value.starts_with("italic") || value.starts_with("oblique"),
                "unicode-range" => face.ranges = value.split(',').filter_map(range).collect(),
                // The last declaration that names a usable source wins.
                "src" => {
                    let urls = sources(value, base);
                    if !urls.is_empty() {
                        face.urls = urls;
                    }
                }
                _ => {}
            }
            Ok(())
        });
    }
    (!face.family.is_empty() && !face.urls.is_empty()).then_some(face)
}

fn range(text: &str) -> Option<(u32, u32)> {
    let text = text.trim().strip_prefix(['U', 'u'])?.strip_prefix('+')?;
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    match text.split_once('-') {
        Some((a, b)) => Some((hex(a)?, hex(b)?)),
        None => Some((hex(&text.replace('?', "0"))?, hex(&text.replace('?', "F"))?)),
    }
}

/// The `url()` entries of `src` whose format can be decoded.
fn sources(value: &str, base: Option<&Url>) -> Vec<Url> {
    let mut input = Parser::new(value);
    let parsed = input.parse_comma_separated(|p| -> Result<Option<Url>, ParseError<()>> {
        let mut url = None;
        let mut usable = true;
        while let Ok(token) = p.next().cloned() {
            match token {
                Token::UnquotedUrl(u) => url = Some(u.to_string()),
                Token::Function(name) => {
                    let text = p.parse_nested_block(|b| -> Result<String, ParseError<()>> { Ok(b.expect_ident_or_string()?.to_string()) });
                    match (&*name.to_ascii_lowercase(), text) {
                        ("url", Ok(t)) => url = Some(t),
                        ("format", Ok(f)) => usable = !matches!(&*f, "embedded-opentype" | "svg"),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let url = url.filter(|_| usable);
        Ok(url.and_then(|u| match base {
            Some(base) => base.join(&u).ok(),
            None => Url::parse(&u).ok(),
        }))
    });
    parsed.unwrap_or_default().into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rules_inside_media_and_skips_unusable_formats() {
        let base = Url::parse("https://a.test/css/x.css").unwrap();
        let css = r#"p { color: red }
            @media screen { @font-face { font-family: "My Font"; font-weight: 700; unicode-range: U+0000-00FF, U+4??;
              src: url(a.eot) format("embedded-opentype"), url("../f/a.woff2") format("woff2"); } }"#;
        let faces = font_faces(css, Some(&base));
        assert_eq!(faces.len(), 1);
        assert_eq!(faces[0].family, "my font");
        assert!(faces[0].bold && !faces[0].italic);
        assert_eq!(faces[0].ranges, [(0, 0xff), (0x400, 0x4ff)]);
        assert_eq!(faces[0].urls, [Url::parse("https://a.test/f/a.woff2").unwrap()]);
    }
}
