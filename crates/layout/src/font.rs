//! Font selection (system and web fonts) and text shaping.
//!
//! Each run of one face is shaped with HarfBuzz rules (`rustybuzz`). Words are
//! not reordered across a line, so right-to-left paragraphs read wrongly.

use std::collections::HashMap;
use std::sync::Arc;

/// Index into [`Fonts`]' table of loaded faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub u32);

pub struct Face {
    pub data: Arc<Vec<u8>>,
    pub index: u32,
    units: f32,
    ascent: f32,
    descent: f32,
    covers: HashMap<char, bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontSpec {
    pub bold: bool,
    pub italic: bool,
    pub monospace: bool,
    pub serif: bool,
    /// The named families wanted, as returned by [`Fonts::intern`].
    pub family: u32,
}

/// One `@font-face` rule's downloaded font.
struct WebFace {
    scope: u64,
    family: Box<str>,
    bold: bool,
    italic: bool,
    ranges: Vec<(u32, u32)>,
    state: WebState,
}

enum WebState {
    /// Declared but not needed yet.
    Declared(Vec<String>),
    Requested,
    Ready(FontId),
}

/// A declared web font that text on the page needs.
pub struct WantedFont {
    pub id: usize,
    pub urls: Vec<String>,
}

/// A positioned glyph, in pixels from the start of the text.
#[derive(Clone, Copy, Debug)]
pub struct Shaped {
    pub font: FontId,
    pub glyph: u32,
    pub x: f32,
    pub y: f32,
}

/// Glyphs of one run in font units: (id, advance, x offset, y offset).
type Run = Arc<[(u32, i32, i32, i32)]>;

pub struct Fonts {
    db: fontdb::Database,
    faces: Vec<Face>,
    loaded: HashMap<fontdb::ID, Option<FontId>>,
    primary: HashMap<FontSpec, FontId>,
    fallback: HashMap<char, Option<FontId>>,
    fallbacks: Vec<FontId>,
    families: Vec<Vec<Box<str>>>,
    web: Vec<WebFace>,
    wanted: Vec<WantedFont>,
    /// The document being laid out; only its web fonts are visible.
    pub scope: u64,
    runs: HashMap<FontId, HashMap<Box<str>, Run>>,
    cached_runs: usize,
}

const MAX_CACHED_RUNS: usize = 200_000;

impl Fonts {
    /// Errors if the system has no usable font.
    pub fn system() -> Result<Fonts, &'static str> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut fonts = Fonts {
            db,
            faces: Vec::new(),
            loaded: HashMap::new(),
            primary: HashMap::new(),
            fallback: HashMap::new(),
            fallbacks: Vec::new(),
            families: vec![Vec::new()],
            web: Vec::new(),
            wanted: Vec::new(),
            scope: 0,
            runs: HashMap::new(),
            cached_runs: 0,
        };
        let spec = FontSpec { bold: false, italic: false, monospace: false, serif: false, family: 0 };
        fonts.select(spec).ok_or("no usable system font found")?;
        Ok(fonts)
    }

    pub fn face(&self, id: FontId) -> &Face {
        &self.faces[id.0 as usize]
    }

    /// A number standing for a list of family names, for [`FontSpec::family`].
    pub fn intern(&mut self, names: &[Box<str>]) -> u32 {
        if names.is_empty() {
            return 0;
        }
        let found = self.families.iter().position(|f| f == names);
        found.unwrap_or_else(|| {
            self.families.push(names.to_vec());
            self.families.len() - 1
        }) as u32
    }

    /// Note an `@font-face` rule of the document `scope`.
    pub fn declare(&mut self, scope: u64, family: &str, bold: bool, italic: bool, ranges: Vec<(u32, u32)>, urls: Vec<String>) {
        self.web.push(WebFace { scope, family: family.into(), bold, italic, ranges, state: WebState::Declared(urls) });
    }

    /// Declared fonts found to be needed since the last call.
    pub fn take_wanted(&mut self) -> Vec<WantedFont> {
        std::mem::take(&mut self.wanted)
    }

    /// Give a wanted font its SFNT bytes. Returns whether they were usable.
    pub fn provide(&mut self, scope: u64, id: usize, data: Vec<u8>) -> bool {
        if self.web.get(id).is_none_or(|w| w.scope != scope) {
            return false;
        }
        let Some(font) = self.add(Arc::new(data), 0) else { return false };
        self.web[id].state = WebState::Ready(font);
        true
    }

    /// Forget a document's web fonts. Ids stay valid, so entries are only emptied.
    pub fn drop_scope(&mut self, scope: u64) {
        for w in self.web.iter_mut().filter(|w| w.scope == scope) {
            (w.scope, w.state) = (u64::MAX, WebState::Requested);
        }
    }

    fn add(&mut self, data: Arc<Vec<u8>>, index: u32) -> Option<FontId> {
        let f = ttf_parser::Face::parse(&data, index).ok()?;
        let face = Face {
            units: f32::from(f.units_per_em()),
            ascent: f32::from(f.ascender()),
            descent: -f32::from(f.descender()),
            index,
            covers: HashMap::new(),
            data: data.clone(),
        };
        self.faces.push(face);
        Some(FontId(self.faces.len() as u32 - 1))
    }

    fn load(&mut self, id: fontdb::ID) -> Option<FontId> {
        if let Some(f) = self.loaded.get(&id) {
            return *f;
        }
        let data = self.db.with_face_data(id, |data, index| (data.to_vec(), index));
        let font = data.and_then(|(data, index)| self.add(Arc::new(data), index));
        self.loaded.insert(id, font);
        font
    }

    /// The face used for `spec` when no web font applies.
    fn select(&mut self, spec: FontSpec) -> Option<FontId> {
        if let Some(&f) = self.primary.get(&spec) {
            return Some(f);
        }
        let generic: &[&str] = if spec.monospace {
            &["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Consolas", "Menlo", "Courier New"]
        } else if spec.serif {
            &["Liberation Serif", "Times New Roman", "DejaVu Serif", "Noto Serif", "Times"]
        } else {
            &["Liberation Sans", "Arial", "Noto Sans", "DejaVu Sans", "Helvetica"]
        };
        let named = self.families[spec.family as usize].clone();
        let mut families: Vec<fontdb::Family> = named.iter().map(|n| &**n).chain(generic.iter().copied()).map(fontdb::Family::Name).collect();
        families.push(fontdb::Family::SansSerif);
        let query = fontdb::Query {
            families: &families,
            weight: if spec.bold { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL },
            stretch: fontdb::Stretch::Normal,
            style: if spec.italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
        };
        let found = self.db.query(&query).or_else(|| self.db.faces().next().map(|f| f.id));
        let font = self.load(found?)?;
        self.primary.insert(spec, font);
        Some(font)
    }

    fn covers(&mut self, font: FontId, c: char) -> bool {
        let face = &mut self.faces[font.0 as usize];
        *face
            .covers
            .entry(c)
            .or_insert_with(|| ttf_parser::Face::parse(&face.data, face.index).is_ok_and(|f| f.glyph_index(c).is_some()))
    }

    /// The web font for `c`, trying the wanted families in order.
    fn web_face(&mut self, spec: FontSpec, c: char) -> Option<FontId> {
        if self.web.is_empty() || spec.family == 0 {
            return None;
        }
        for name in self.families[spec.family as usize].clone() {
            let mut best: Vec<(u8, usize)> = self
                .web
                .iter()
                .enumerate()
                .filter(|(_, w)| w.scope == self.scope && w.family == name)
                .filter(|(_, w)| w.ranges.is_empty() || w.ranges.iter().any(|&(a, b)| (a..=b).contains(&u32::from(c))))
                .map(|(i, w)| (u8::from(w.bold != spec.bold) + u8::from(w.italic != spec.italic) * 2, i))
                .collect();
            best.sort_by_key(|b| b.0);
            let Some(&(closest, _)) = best.first() else { continue };
            for (rank, i) in best {
                match &mut self.web[i].state {
                    WebState::Ready(font) => {
                        let font = *font;
                        if self.covers(font, c) {
                            return Some(font);
                        }
                    }
                    WebState::Declared(urls) if rank == closest => {
                        self.wanted.push(WantedFont { id: i, urls: std::mem::take(urls) });
                        self.web[i].state = WebState::Requested;
                    }
                    _ => {}
                }
            }
        }
        None
    }

    /// The face to draw `c` with.
    fn face_for(&mut self, spec: FontSpec, c: char) -> FontId {
        if let Some(f) = self.web_face(spec, c) {
            return f;
        }
        let primary = self.select(spec).expect("checked in Fonts::system");
        if c.is_control() || self.covers(primary, c) {
            return primary;
        }
        if let Some(&f) = self.fallback.get(&c) {
            return f.unwrap_or(primary);
        }
        // Faces that have helped before usually cover the neighbouring characters.
        let found = self.fallbacks.clone().into_iter().find(|&f| self.covers(f, c)).or_else(|| {
            let id = self.db.faces().map(|f| f.id).find(|&id| {
                self.db.with_face_data(id, |d, i| ttf_parser::Face::parse(d, i).is_ok_and(|f| f.glyph_index(c).is_some())) == Some(true)
            })?;
            let font = self.load(id)?;
            self.fallbacks.push(font);
            Some(font)
        });
        self.fallback.insert(c, found);
        found.unwrap_or(primary)
    }

    fn run(&mut self, font: FontId, text: &str) -> Run {
        if let Some(r) = self.runs.get(&font).and_then(|m| m.get(text)) {
            return r.clone();
        }
        let face = &self.faces[font.0 as usize];
        let run: Run = match rustybuzz::Face::from_slice(&face.data, face.index) {
            Some(f) => {
                let mut buffer = rustybuzz::UnicodeBuffer::new();
                buffer.push_str(text);
                buffer.guess_segment_properties();
                let shaped = rustybuzz::shape(&f, &[], buffer);
                shaped
                    .glyph_infos()
                    .iter()
                    .zip(shaped.glyph_positions())
                    .map(|(i, p)| (i.glyph_id, p.x_advance, p.x_offset, p.y_offset))
                    .collect()
            }
            None => Arc::from([]),
        };
        if self.cached_runs >= MAX_CACHED_RUNS {
            self.runs.clear();
            self.cached_runs = 0;
        }
        self.cached_runs += 1;
        self.runs.entry(font).or_default().insert(text.into(), run.clone());
        run
    }

    /// Shape `text`, passing each glyph to `out`; returns the total advance.
    pub fn shape(&mut self, spec: FontSpec, text: &str, size: f32, letter_spacing: f32, mut out: impl FnMut(Shaped)) -> f32 {
        let mut pen = 0.0;
        let mut start = 0;
        let mut current = None;
        let mut emit = |fonts: &mut Fonts, font: FontId, run: &str, pen: &mut f32| {
            let scale = size / fonts.faces[font.0 as usize].units;
            for &(glyph, advance, dx, dy) in fonts.run(font, run).iter() {
                out(Shaped { font, glyph, x: *pen + dx as f32 * scale, y: -(dy as f32) * scale });
                *pen += advance as f32 * scale;
                if advance != 0 {
                    *pen += letter_spacing;
                }
            }
        };
        for (i, c) in text.char_indices() {
            // Joiners, selectors and combining marks stay with their base.
            let attached = matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{300}'..='\u{36f}');
            let font = match current {
                Some(f) if attached => f,
                _ => self.face_for(spec, c),
            };
            if current.is_some_and(|f| f != font) {
                if let Some(f) = current {
                    emit(self, f, &text[start..i], &mut pen);
                }
                start = i;
            }
            current = Some(font);
        }
        if let Some(f) = current {
            emit(self, f, &text[start..], &mut pen);
        }
        pen
    }

    /// Ascent and descent in pixels for the first face of `spec`.
    pub fn line_metrics(&mut self, spec: FontSpec, size: f32) -> (f32, f32) {
        let f = self.web_face(spec, 'x').or_else(|| self.select(spec)).expect("checked in Fonts::system");
        let f = &self.faces[f.0 as usize];
        (f.ascent * size / f.units, f.descent * size / f.units)
    }
}
