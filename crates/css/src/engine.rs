use crate::convert::convert;
use crate::animation::Animator;
use std::collections::HashSet;
use stylo_dom::ElementState;
use crate::dom::{El, Tree};
use crate::style::{Display, Style};
use rz_dom::{Document, NodeData, NodeId};
use servo_arc::Arc;
use std::rc::Rc;
use style::context::{
    QuirksMode, RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext, StyleContext,
};
use style::device::Device;
use style::device::servo::{FontMetricsProvider, MediaData};
use style::dom::{TElement, TNode};
use style::font_metrics::FontMetrics;
use style::global_style_data::GLOBAL_STYLE_DATA;
use style::media_queries::{MediaList, MediaType};
use style::properties::declaration_block::parse_style_attribute;
use style::properties::style_structs::Font;
use style::properties::ComputedValues;
use style::queries::values::{PrefersColorScheme, PrefersContrast, PrefersReducedMotion, PrefersReducedTransparency};
use style::selector_parser::{PseudoElement, SnapshotMap};
use style::servo::media_features::PointerCapabilities;
use style::shared_lock::{SharedRwLock, StylesheetGuards};
use style::stylesheets::{AllowImportRules, CssRuleType, DocumentStyleSheet, Origin, Stylesheet, UrlExtraData};
use style::stylist::Stylist;
use style::thread_state::ThreadState;
use style::traversal::{DomTraversal, recalc_style_at};
use style::traversal_flags::TraversalFlags;
use style::values::computed::CSSPixelLength;
use style::values::computed::font::{GenericFontFamily, QueryFontMetricsFlags};
use url::Url;

pub type StyleMap = Vec<Option<Rc<Style>>>;

#[derive(Debug)]
struct Metrics;

impl FontMetricsProvider for Metrics {
    // Stylo falls back to fractions of the font size for `ex` and `ch`.
    fn query_font_metrics(&self, _: bool, _: &Font, _: CSSPixelLength, _: QueryFontMetricsFlags) -> FontMetrics {
        FontMetrics::default()
    }
    fn base_size_for_generic(&self, generic: GenericFontFamily) -> style::values::computed::Length {
        style::values::computed::Length::new(if generic == GenericFontFamily::Monospace { 13.0 } else { 16.0 })
    }
}

struct NoPainters;
impl RegisteredSpeculativePainters for NoPainters {
    fn get(&self, _: &style::Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        None
    }
}

struct Recalc<'a>(SharedStyleContext<'a>);

impl<'d> DomTraversal<El<'d>> for Recalc<'_> {
    fn process_preorder<F: FnMut(El<'d>)>(
        &self,
        context: &mut StyleContext<El<'d>>,
        node: El<'d>,
        note_child: F,
    ) {
        if let Some(el) = node.as_element() {
            // SAFETY: the traversal is sequential and owns the tree.
            let mut data = unsafe { el.ensure_data() };
            recalc_style_at(self, context, el, &mut data, note_child);
            // SAFETY: as above.
            unsafe { el.unset_dirty_descendants() };
        }
    }
    fn needs_postorder_traversal() -> bool {
        false
    }
    fn process_postorder(&self, _: &mut StyleContext<El<'d>>, _: El<'d>) {}
    fn shared_context(&self) -> &SharedStyleContext<'_> {
        &self.0
    }
}

fn device(viewport: (f32, f32)) -> Device {
    let size = euclid::Size2D::new(viewport.0, viewport.1);
    let scale = euclid::Scale::new(1.0);
    Device::new(
        ComputedValues::initial_values_with_font_override(Font::initial_values()),
        Box::new(Metrics),
        "Submit".into(),
        (0x52, 0x7a),
        MediaData {
            media_type: MediaType::screen(),
            viewport_size: size,
            device_size: size * scale,
            device_pixel_ratio: scale,
            quirks_mode: QuirksMode::NoQuirks,
            prefers_color_scheme: if crate::DARK.load(std::sync::atomic::Ordering::Relaxed) { PrefersColorScheme::Dark } else { PrefersColorScheme::Light },
            prefers_contrast: PrefersContrast::NoPreference,
            prefers_reduced_motion: PrefersReducedMotion::NoPreference,
            prefers_reduced_transparency: PrefersReducedTransparency::NoPreference,
            primary_pointer_capabilities: PointerCapabilities::default(),
            all_pointer_capabilities: PointerCapabilities::default(),
        },
    )
}

/// The stylesheets of one document.
pub struct Styles {
    animator: Animator,
    started: std::time::Instant,
    /// The hovered element and its ancestors.
    pub hovered: HashSet<NodeId>,
    hover_rules: crate::hover::HoverRules,
    pub focused: Option<NodeId>,
    lock: SharedRwLock,
    sheets: Vec<DocumentStyleSheet>,
    /// Rebuilt when the viewport or the sheet list changes.
    stylist: Option<(((f32, f32), bool), Stylist)>,
}

fn url_data(url: Option<&Url>) -> UrlExtraData {
    UrlExtraData::from(url.cloned().unwrap_or_else(|| Url::parse("about:blank").expect("valid")))
}

impl Default for Styles {
    fn default() -> Self {
        // Stylo leaves some properties off outside Gecko; icons need masks.
        stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
        let mut s = Styles { hovered: Default::default(), hover_rules: Default::default(), focused: None, animator: Default::default(), started: std::time::Instant::now(),  lock: SharedRwLock::new(), sheets: Vec::new(), stylist: None };
        s.push(include_str!("ua.css"), None, Origin::UserAgent, "");
        s
    }
}

impl Styles {
    fn push(&mut self, css: &str, url: Option<&Url>, origin: Origin, media: &str) {
        // A sheet's `media` attribute is equivalent to wrapping it in `@media`.
        let wrapped;
        let css = if media.is_empty() || media.eq_ignore_ascii_case("all") {
            css
        } else if media.contains(['{', '}', ';']) {
            return;
        } else {
            wrapped = format!("@media {media} {{\n{css}\n}}");
            &wrapped
        };
        let sheet = Stylesheet::from_str(
            css,
            url_data(url),
            origin,
            Arc::new(self.lock.wrap(MediaList::empty())),
            self.lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        );
        self.sheets.push(DocumentStyleSheet(Arc::new(sheet)));
        self.stylist = None;
    }

    /// Append an author stylesheet. `@import` is not followed.
    pub fn add(&mut self, css: &str, url: Option<&Url>, media: &str) {
        self.animator.add_sheet(css);
        self.hover_rules.add_sheet(css);
        self.push(css, url, Origin::Author, media);
    }

    /// Move the hover chain; returns whether styles may differ as a result.
    pub fn hover(&mut self, doc: &Document, chain: HashSet<NodeId>) -> bool {
        let restyle = self.hovered.symmetric_difference(&chain).any(|&n| (n.0 as usize) < doc.len() && self.hover_rules.matches(doc, n));
        self.hovered = chain;
        restyle
    }

    /// Whether an animation or transition needs another frame.
    pub fn animating(&self) -> bool {
        self.animator.running
    }

    /// Compute styles for every rendered element and text node.
    pub fn compute(&mut self, doc: &Document, viewport: (f32, f32)) -> StyleMap {
        let mut tree = Tree::new(doc, self.lock.clone());
        for &n in &self.hovered {
            if (n.0 as usize) < doc.len() {
                tree.side_mut(n).interaction |= ElementState::HOVER;
            }
        }
        if let Some(n) = self.focused.filter(|n| (n.0 as usize) < doc.len()) {
            tree.side_mut(n).interaction |= ElementState::FOCUS | ElementState::FOCUSRING;
            for a in std::iter::once(n).chain(doc.ancestors(n)) {
                tree.side_mut(a).interaction |= ElementState::FOCUS_WITHIN;
            }
        }
        self.parse_attributes(&mut tree);

        let entered = !style::thread_state::get().contains(ThreadState::LAYOUT);
        if entered {
            style::thread_state::enter(ThreadState::LAYOUT);
        }
        // The key includes the colour scheme, which media queries depend on.
        let dark = crate::DARK.load(std::sync::atomic::Ordering::Relaxed);
        if !matches!(&self.stylist, Some((v, _)) if *v == (viewport, dark)) {
            let mut stylist = Stylist::new(device(viewport), QuirksMode::NoQuirks);
            let guard = self.lock.read();
            for sheet in &self.sheets {
                stylist.append_stylesheet(sheet.clone(), &guard);
            }
            self.stylist = Some(((viewport, dark), stylist));
        }
        let stylist = &mut self.stylist.as_mut().expect("just built").1;

        let mut out: StyleMap = vec![None; doc.len()];
        out[0] = Some(Rc::new(Style { display: Display::Block, ..Style::initial() }));
        let root = doc.children(NodeId::DOCUMENT).find(|&c| doc.element(c).is_some());
        if let Some(root) = root {
            let guard = self.lock.read();
            let guards = StylesheetGuards { author: &guard, ua_or_user: &guard };
            let root = tree.el(root);
            stylist.flush(&guards).process_style(root, None);
            let snapshots = SnapshotMap::new();
            let shared = SharedStyleContext {
                traversal_flags: TraversalFlags::empty(),
                stylist,
                options: GLOBAL_STYLE_DATA.options.clone(),
                guards,
                visited_styles_enabled: false,
                animations: Default::default(),
                current_time_for_animations: 0.0,
                snapshot_map: &snapshots,
                registered_speculative_painters: &NoPainters,
            };
            let token = Recalc::pre_traverse(root, &shared);
            if token.should_traverse() {
                style::driver::traverse_dom(&Recalc(shared), token, None);
            }
        }

        let now = self.started.elapsed().as_secs_f64();
        self.animator.running = false;
        // Pre-order: a parent is always converted before its children.
        for n in doc.descendants(NodeId::DOCUMENT) {
            let Some(parent) = doc.node(n).parent.and_then(|p| out[p.0 as usize].clone()) else { continue };
            if parent.display == Display::None {
                continue;
            }
            match &doc.node(n).data {
                NodeData::Text(_) => out[n.0 as usize] = Some(Rc::new(Style::text_of(&parent))),
                NodeData::Element(_) => {
                    let el = tree.el(n);
                    let Some(data) = el.borrow_data() else { continue };
                    let Some(values) = data.styles.get_primary() else { continue };
                    let mut own = convert(values, &parent);
                    if let Some(timing) = crate::timing::timing(values) {
                        self.animator.apply(n, &timing, &mut own, parent.opacity, now);
                    }
                    let pseudo = |which: PseudoElement| {
                        let values = data.styles.pseudos.get(&which)?;
                        let text = generated(values)?;
                        let style = convert(values, &own);
                        (style.display != Display::None).then(|| Box::new((text, std::sync::Arc::new(style))))
                    };
                    let (before, after) = (pseudo(PseudoElement::Before), pseudo(PseudoElement::After));
                    (own.before, own.after) = (before, after);
                    out[n.0 as usize] = Some(Rc::new(own));
                }
                _ => {}
            }
        }
        if entered {
            style::thread_state::exit(ThreadState::LAYOUT);
        }
        out
    }

    /// Parse `style=""` and legacy presentational attributes.
    fn parse_attributes(&self, tree: &mut Tree) {
        let url = url_data(None);
        let doc = tree.doc;
        let parse = |css: &str| {
            Arc::new(self.lock.wrap(parse_style_attribute(css, &url, None, QuirksMode::NoQuirks, CssRuleType::Style)))
        };
        for n in doc.descendants(NodeId::DOCUMENT) {
            let Some(e) = doc.element(n) else { continue };
            let side = tree.side_mut(n);
            side.style_attr = e.attr("style").map(parse);
            let hints = presentational_hints(e);
            side.hints = (!hints.is_empty()).then(|| parse(&hints));
        }
    }
}

/// The text of a `::before` or `::after` box; `None` if it generates no box.
fn generated(values: &ComputedValues) -> Option<String> {
    use style::values::generics::counters::{Content, ContentItem};
    let Content::Items(content) = values.get_counters().slow_clone_content() else { return None };
    let mut out = String::new();
    for item in content.items.iter().take(content.alt_start) {
        match item {
            ContentItem::String(s) => out.push_str(s),
            ContentItem::OpenQuote => out.push('\u{201c}'),
            ContentItem::CloseQuote => out.push('\u{201d}'),
            _ => {}
        }
    }
    Some(out)
}

/// Legacy HTML attributes, as a declaration list.
fn presentational_hints(el: &rz_dom::Element) -> String {
    let mut out = String::new();
    // Values are single tokens; anything that could add declarations is dropped.
    let safe = |v: &str| v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '%' | '.' | '-'));
    for (name, v) in &el.attrs {
        if !safe(v) || v.is_empty() {
            continue;
        }
        let property = match (&**name, &*el.name) {
            ("bgcolor", _) => "background-color",
            ("text", "body") | ("color", "font") => "color",
            ("align", "div" | "p" | "td" | "th" | "tr" | "h1" | "h2" | "h3") => "text-align",
            ("cellspacing", "table") => "border-spacing",
            ("valign", "td" | "th" | "tr") => "vertical-align",
            ("width", "table" | "td" | "th" | "img" | "canvas" | "iframe" | "video" | "svg") => "width",
            ("height", "img" | "canvas" | "iframe" | "video" | "svg" | "td" | "tr") => "height",
            _ => continue,
        };
        let px = matches!(property, "width" | "height" | "border-spacing") && v.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        let v = if property == "text-align" && v.eq_ignore_ascii_case("center") { "-moz-center" } else { v };
        out.push_str(property);
        out.push(':');
        out.push_str(v);
        out.push_str(if px { "px;" } else { ";" });
    }
    out
}
