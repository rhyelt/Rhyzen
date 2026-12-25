//! `@keyframes` animations and transitions of opacity, `translate()`,
//! `rotate()`, `scale()`, `color` and `background-color`. Other properties change at once.

use crate::style::{Color, Len, Style};
use cssparser::{ParseError, Parser, Token};
use rz_dom::NodeId;
use std::collections::HashMap;

/// What a style asks for, read from computed values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timing {
    /// `animation-name`; empty for none.
    pub name: String,
    pub duration: f32,
    pub delay: f32,
    pub iterations: f32,
    pub alternate: bool,
    /// `animation-fill-mode` keeps the last keyframe.
    pub forwards: bool,
    pub linear: bool,
    /// The longest `transition-duration` and its delay.
    pub transition: f32,
    pub transition_delay: f32,
}

/// The values that can move.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Values {
    opacity: Option<f32>,
    translate: Option<(Len, Len)>,
    /// Rotation in radians, then the two scale factors.
    turn: Option<[f32; 3]>,
    color: Option<Color>,
    background: Option<Color>,
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Values {
    fn blend(&self, to: &Values, t: f32) -> Values {
        let len = |a: Len, b: Len| Len { px: mix(a.px, b.px, t), pct: mix(a.pct, b.pct, t) };
        let color = |a: Color, b: Color| {
            let c = |x: u8, y: u8| mix(f32::from(x), f32::from(y), t).round() as u8;
            // A transparent end takes the other's hue.
            let (a, b) = (if a.a == 0 { Color { a: 0, ..b } } else { a }, if b.a == 0 { Color { a: 0, ..a } } else { b });
            Color { r: c(a.r, b.r), g: c(a.g, b.g), b: c(a.b, b.b), a: c(a.a, b.a) }
        };
        Values {
            opacity: self.opacity.zip(to.opacity).map(|(a, b)| mix(a, b, t)),
            translate: self.translate.zip(to.translate).map(|(a, b)| (len(a.0, b.0), len(a.1, b.1))),
            turn: self.turn.zip(to.turn).map(|(a, b)| std::array::from_fn(|i| mix(a[i], b[i], t))),
            color: self.color.zip(to.color).map(|(a, b)| color(a, b)),
            background: self.background.zip(to.background).map(|(a, b)| color(a, b)),
        }
    }
}

type Keyframes = Vec<(f32, Values)>;

#[derive(Default)]
pub struct Animator {
    keyframes: HashMap<String, Keyframes>,
    /// (node, animation name) to when it started.
    started: HashMap<(NodeId, String), f64>,
    /// Each transitioning node's last target values.
    targets: HashMap<NodeId, Values>,
    moving: HashMap<NodeId, (Values, Values, f64, f32)>,
    /// Something will look different on the next frame.
    pub running: bool,
}

fn ease(t: f32, linear: bool) -> f32 {
    if linear { t } else { t * t * (3.0 - 2.0 * t) }
}

impl Animator {
    /// Collect the `@keyframes` rules of a stylesheet.
    pub fn add_sheet(&mut self, css: &str) {
        if css.contains("keyframes") {
            scan(&mut Parser::new(css), &mut self.keyframes, 0);
        }
    }

    /// Adjust `style` of `node` for the time `now`, in seconds. `opacity` is the
    /// element's own, which `style` holds multiplied by `inherited`.
    pub fn apply(&mut self, node: NodeId, timing: &Timing, style: &mut Style, inherited: f32, now: f64) {
        let own = if inherited > 0.0 { style.opacity / inherited } else { 1.0 };
        let base = Values { opacity: Some(own), translate: Some(style.translate), turn: Some([style.rotate, style.scale.0, style.scale.1]), color: Some(style.color), background: Some(style.background) };
        let mut shown = base;
        if timing.transition > 0.0 {
            let previous = self.targets.insert(node, base);
            if let Some(previous) = previous.filter(|&p| p != base) {
                let from = self.current(node, now).unwrap_or(previous);
                self.moving.insert(node, (from, base, now + f64::from(timing.transition_delay), timing.transition));
            }
            if let Some(v) = self.current(node, now) {
                shown = v;
                self.running = true;
            } else {
                self.moving.remove(&node);
            }
        }
        if let Some(frames) = self.keyframes.get(&timing.name).filter(|f| timing.duration > 0.0 && f.iter().any(|f| f.1 != Values::default())) {
            let start = *self.started.entry((node, timing.name.clone())).or_insert(now);
            let elapsed = (now - start) as f32 - timing.delay;
            let cycles = elapsed / timing.duration;
            let done = cycles >= timing.iterations;
            self.running |= !done && style.visible;
            if (!done && elapsed >= 0.0) || (done && timing.forwards) {
                let cycles = cycles.clamp(0.0, timing.iterations);
                let index = if done { (cycles - 0.0001).max(0.0).floor() } else { cycles.floor() };
                let mut t = (cycles - index).clamp(0.0, 1.0);
                if timing.alternate && index as u64 % 2 == 1 {
                    t = 1.0 - t;
                }
                shown = sample(frames, &shown, t, timing.linear);
            }
        }
        if shown != base {
            style.opacity = inherited * shown.opacity.unwrap_or(own).clamp(0.0, 1.0);
            style.translate = shown.translate.unwrap_or(style.translate);
            style.color = shown.color.unwrap_or(style.color);
            if let Some([rotate, x, y]) = shown.turn {
                (style.rotate, style.scale) = (rotate, (x, y));
            }
            style.background = shown.background.unwrap_or(style.background);
        }
    }

    /// Where a node's transition is, unless it has finished.
    fn current(&self, node: NodeId, now: f64) -> Option<Values> {
        let (from, to, start, duration) = self.moving.get(&node)?;
        let t = ((now - start) as f32 / duration).max(0.0);
        (t < 1.0).then(|| from.blend(to, ease(t, false)))
    }
}

/// The values at `t` in 0..1; a property missing from the ends uses `base`.
fn sample(frames: &Keyframes, base: &Values, t: f32, linear: bool) -> Values {
    let pick = |get: fn(&Values) -> bool| {
        let has: Vec<&(f32, Values)> = frames.iter().filter(|f| get(&f.1)).collect();
        if has.is_empty() {
            return None;
        }
        let before = has.iter().rev().find(|f| f.0 <= t).map_or((0.0, *base), |f| (f.0, f.1));
        let after = has.iter().find(|f| f.0 >= t).map_or((1.0, *base), |f| (f.0, f.1));
        let span = after.0 - before.0;
        let part = if span > 0.0 { ease((t - before.0) / span, linear) } else { 0.0 };
        Some(before.1.blend(&after.1, part))
    };
    Values {
        opacity: pick(|v| v.opacity.is_some()).and_then(|v| v.opacity).or(base.opacity),
        translate: pick(|v| v.translate.is_some()).and_then(|v| v.translate).or(base.translate),
        turn: pick(|v| v.turn.is_some()).and_then(|v| v.turn).or(base.turn),
        color: pick(|v| v.color.is_some()).and_then(|v| v.color).or(base.color),
        background: pick(|v| v.background.is_some()).and_then(|v| v.background).or(base.background),
    }
}

fn scan(input: &mut Parser, out: &mut HashMap<String, Keyframes>, depth: u8) {
    let mut at_keyframes = false;
    let mut name = String::new();
    while let Ok(token) = input.next().cloned() {
        match token {
            Token::AtKeyword(k) => at_keyframes = k.to_ascii_lowercase().ends_with("keyframes"),
            Token::Ident(i) if at_keyframes => name = i.to_string(),
            Token::QuotedString(s) if at_keyframes => name = s.to_string(),
            Token::CurlyBracketBlock if depth < 8 && out.len() < 1024 => {
                let frames = std::mem::take(&mut at_keyframes);
                let name = std::mem::take(&mut name);
                let _ = input.parse_nested_block(|block| -> Result<(), ParseError<()>> {
                    if frames {
                        out.insert(name, keyframes(block));
                    } else {
                        scan(block, out, depth + 1);
                    }
                    Ok(())
                });
            }
            Token::Semicolon => at_keyframes = false,
            _ => {}
        }
    }
}

fn keyframes(input: &mut Parser) -> Keyframes {
    let mut out: Keyframes = Vec::new();
    let mut offsets = Vec::new();
    while let Ok(token) = input.next().cloned() {
        match token {
            Token::Percentage { unit_value, .. } => offsets.push(unit_value),
            Token::Ident(i) if i.eq_ignore_ascii_case("from") => offsets.push(0.0),
            Token::Ident(i) if i.eq_ignore_ascii_case("to") => offsets.push(1.0),
            Token::CurlyBracketBlock => {
                let mut values = Values::default();
                let _ = input.parse_nested_block(|block| -> Result<(), ParseError<()>> {
                    let start = block.position();
                    while block.next().is_ok() {}
                    values = declarations(block.slice_from(start));
                    Ok(())
                });
                out.extend(offsets.drain(..).map(|o| (o.clamp(0.0, 1.0), values)));
            }
            _ => {}
        }
        if out.len() > 256 {
            break;
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

fn declarations(text: &str) -> Values {
    let mut v = Values::default();
    for declaration in text.split(';') {
        let Some((name, value)) = declaration.split_once(':') else { continue };
        let value = value.trim().to_ascii_lowercase();
        match &*name.trim().to_ascii_lowercase() {
            "opacity" => {
                v.opacity = match value.strip_suffix('%') {
                    Some(p) => p.trim().parse::<f32>().ok().map(|p| p / 100.0),
                    None => value.parse().ok(),
                }
            }
            "transform" => (v.translate, v.turn) = (translation(&value), turn(&value)),
            "rotate" => v.turn = Some([angle(&value).unwrap_or(0.0), 1.0, 1.0]),
            "scale" => {
                let mut parts = value.split_whitespace().filter_map(|p| p.parse::<f32>().ok());
                if let Some(x) = parts.next() {
                    v.turn = Some([0.0, x, parts.next().unwrap_or(x)]);
                }
            }
            "color" => v.color = color(&value),
            "background-color" | "background" => v.background = color(&value),
            _ => {}
        }
    }
    v
}

/// The `translate` functions of a `transform`; `none` is no movement.
fn translation(value: &str) -> Option<(Len, Len)> {
    if value == "none" {
        return Some((Len::ZERO, Len::ZERO));
    }
    let length = |s: &str| {
        let s = s.trim();
        if let Some(p) = s.strip_suffix('%') {
            return p.parse().ok().map(|pct| Len { px: 0.0, pct });
        }
        let number = s.strip_suffix("px").unwrap_or(s);
        number.parse().ok().map(Len::px)
    };
    let mut out = None;
    for part in value.split(')') {
        let Some((function, args)) = part.trim().split_once('(') else { continue };
        let mut args = args.split(',');
        let (first, second) = (args.next().and_then(length), args.next().and_then(length));
        match function {
            "translate" | "translate3d" => out = first.map(|x| (x, second.unwrap_or(Len::ZERO))),
            "translatex" => out = first.map(|x| (x, out.map_or(Len::ZERO, |o: (Len, Len)| o.1))),
            "translatey" => out = first.map(|y| (out.map_or(Len::ZERO, |o: (Len, Len)| o.0), y)),
            _ => {}
        }
    }
    out
}

fn angle(s: &str) -> Option<f32> {
    let s = s.trim();
    for (unit, radians) in [("deg", std::f32::consts::PI / 180.0), ("grad", std::f32::consts::PI / 200.0), ("rad", 1.0), ("turn", std::f32::consts::TAU)] {
        if let Some(n) = s.strip_suffix(unit) {
            return n.trim().parse::<f32>().ok().map(|n| n * radians);
        }
    }
    (s == "0").then_some(0.0)
}

/// The `rotate` and `scale` functions of a `transform`.
fn turn(value: &str) -> Option<[f32; 3]> {
    let identity = [0.0, 1.0, 1.0];
    if value == "none" {
        return Some(identity);
    }
    let mut out = None;
    for part in value.split(')') {
        let Some((function, args)) = part.trim().split_once('(') else { continue };
        let numbers: Vec<f32> = args.split(',').filter_map(|a| a.trim().parse().ok()).collect();
        let mut next = out.unwrap_or(identity);
        match (function, numbers.first()) {
            ("rotate" | "rotatez", _) => next[0] += angle(args)?,
            ("scale" | "scale3d", Some(&x)) => (next[1], next[2]) = (next[1] * x, next[2] * numbers.get(1).copied().unwrap_or(x)),
            ("scalex", Some(&x)) => next[1] *= x,
            ("scaley", Some(&y)) => next[2] *= y,
            _ => continue,
        }
        out = Some(next);
    }
    out
}

/// Hex, `rgb()`/`rgba()` and the commonest keywords.
fn color(value: &str) -> Option<Color> {
    let rgba = |r, g, b, a| Some(Color { r, g, b, a });
    match value {
        "transparent" => return rgba(0, 0, 0, 0),
        "white" => return rgba(255, 255, 255, 255),
        "black" => return rgba(0, 0, 0, 255),
        "red" => return rgba(255, 0, 0, 255),
        "blue" => return rgba(0, 0, 255, 255),
        "green" => return rgba(0, 128, 0, 255),
        _ => {}
    }
    if let Some(hex) = value.strip_prefix('#').filter(|h| h.is_ascii()) {
        let wide: String = if hex.len() < 6 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex.to_owned() };
        let byte = |i: usize| wide.get(i..i + 2).and_then(|s| u8::from_str_radix(s, 16).ok());
        return rgba(byte(0)?, byte(2)?, byte(4)?, byte(6).unwrap_or(255));
    }
    let inner = value.strip_prefix("rgb")?.trim_start_matches('a').strip_prefix('(')?.strip_suffix(')')?;
    let parts: Vec<f32> = inner.split([',', ' ', '/']).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    let byte = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    match parts[..] {
        [r, g, b] => rgba(byte(r), byte(g), byte(b), 255),
        [r, g, b, a] => rgba(byte(r), byte(g), byte(b), byte(a * 255.0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fade_runs_then_holds_its_last_frame() {
        let mut a = Animator::default();
        a.add_sheet("@media screen { @keyframes in { from { opacity: 0 } to { opacity: 1 } } }");
        let timing = Timing { name: "in".into(), duration: 1.0, iterations: 1.0, forwards: true, linear: true, ..Timing::default() };
        let at = |a: &mut Animator, now| {
            let mut s = Style::initial();
            a.running = false;
            a.apply(NodeId(1), &timing, &mut s, 1.0, now);
            (s.opacity, a.running)
        };
        assert_eq!(at(&mut a, 0.0), (0.0, true));
        assert_eq!(at(&mut a, 0.5), (0.5, true));
        assert_eq!(at(&mut a, 2.0), (1.0, false));
    }
}
