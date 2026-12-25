//! Stylo's and `selectors`' DOM traits over `rz_dom::Document`.
//!
//! Per-element data Stylo needs lives in a side table ([`Tree`]) built for one
//! restyle or query, so the DOM itself stays independent of the style engine.

use rz_dom::{Document, NodeData, NodeId};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::{BLOOM_HASH_MASK, BloomFilter};
use selectors::matching::{ElementSelectorFlags, MatchingContext, VisitedHandlingMode};
use selectors::sink::Push;
use selectors::{Element as SelectorElement, OpaqueElement};
use servo_arc::{Arc, ArcBorrow};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use style::applicable_declarations::ApplicableDeclarationBlock;
use style::bloom::each_relevant_element_hash;
use style::context::{QuirksMode, SharedStyleContext};
use style::data::{ElementDataMut, ElementDataRef, ElementDataWrapper};
use style::dom::{LayoutIterator, NodeInfo, OpaqueNode, TDocument, TElement, TNode, TShadowRoot};
use style::properties::{ComputedValues, PropertyDeclarationBlock};
use style::rule_tree::{CascadeLevel, CascadeOrigin, StyleSourceBorrow};
use style::selector_parser::{NonTSPseudoClass, PseudoElement, RestyleDamage, SelectorImpl, SelectorParser};
use style::shared_lock::{Locked, SharedRwLock};
use style::stylesheets::layer_rule::LayerOrder;
use style::stylesheets::scope_rule::ImplicitScopeRoot;
use style::values::{AtomIdent, AtomString};
use style::{Atom, LocalName as StyleLocalName, Namespace as StyleNamespace};
use stylo_dom::ElementState;
use web_atoms::{LocalName, Namespace, local_name, ns};

pub(crate) struct Side {
    id_: NodeId,
    tree: *const (),
    local: LocalName,
    ns: Namespace,
    id: Option<Atom>,
    classes: Vec<Atom>,
    attrs: Vec<LocalName>,
    pub style_attr: Option<Arc<Locked<PropertyDeclarationBlock>>>,
    pub hints: Option<Arc<Locked<PropertyDeclarationBlock>>>,
    pub data: ElementDataWrapper,
    has_data: AtomicBool,
    dirty: AtomicBool,
    flags: AtomicUsize,
    /// Hover and focus, set by the embedder.
    pub interaction: ElementState,
}

impl Default for Side {
    fn default() -> Self {
        Side {
            id_: NodeId::DOCUMENT,
            tree: std::ptr::null(),
            local: local_name!(""),
            ns: ns!(html),
            id: None,
            classes: Vec::new(),
            attrs: Vec::new(),
            style_attr: None,
            hints: None,
            data: Default::default(),
            has_data: Default::default(),
            dirty: Default::default(),
            flags: Default::default(),
            interaction: ElementState::empty(),
        }
    }
}

pub(crate) struct Tree<'d> {
    pub doc: &'d Document,
    /// Filled on first use: a query touches few of a large page's nodes.
    sides: Vec<OnceLock<Box<Side>>>,
    pub lock: SharedRwLock,
}

// SAFETY: `ElementDataWrapper` and the back pointer are not `Sync`, but a `Tree` is created, traversed
// and dropped on one thread: `engine` always passes no thread pool to
// `traverse_dom`, and no handle outlives the call that created the tree.
unsafe impl Sync for Tree<'_> {}
// SAFETY: as above; sides never leave their tree.
unsafe impl Sync for Side {}

impl<'d> Tree<'d> {
    pub fn new(doc: &'d Document, lock: SharedRwLock) -> Box<Self> {
        let mut sides = Vec::new();
        sides.resize_with(doc.len(), OnceLock::new);
        Box::new(Tree { doc, sides, lock })
    }

    fn side(&self, id: NodeId) -> &Side {
        self.sides[id.0 as usize].get_or_init(|| self.build(id))
    }

    /// The side of a node, to be adjusted before matching or styling.
    pub fn side_mut(&mut self, id: NodeId) -> &mut Side {
        self.side(id);
        self.sides[id.0 as usize].get_mut().expect("just built")
    }

    fn build(&self, n: NodeId) -> Box<Side> {
        let mut side = Box::new(Side { id_: n, tree: std::ptr::from_ref(self).cast(), ..Side::default() });
        let Some(e) = self.doc.element(n) else { return side };
        // The namespace comes from the nearest `svg` or `math` ancestor.
        let elements = std::iter::once(n).chain(self.doc.ancestors(n)).filter_map(|a| self.doc.element(a));
        for name in elements.map(|e| &*e.name) {
            match name {
                "svg" => side.ns = ns!(svg),
                "math" => side.ns = ns!(mathml),
                _ => continue,
            }
            break;
        }
        side.local = LocalName::from(&*e.name);
        side.id = e.attr("id").map(Atom::from);
        side.classes = e.attr("class").into_iter().flat_map(str::split_ascii_whitespace).map(Atom::from).collect();
        side.attrs = e.attrs.iter().map(|(n, _)| LocalName::from(&**n)).collect();
        side
    }

    pub fn el(&self, id: NodeId) -> El<'_> {
        El(self.side(id))
    }
}

/// A node handle. Also serves as Stylo's document and shadow root types.
/// Stylo requires it to be pointer sized.
#[derive(Clone, Copy)]
pub(crate) struct El<'a>(&'a Side);

impl PartialEq for El<'_> {
    fn eq(&self, o: &Self) -> bool {
        std::ptr::eq(self.0, o.0)
    }
}
impl Eq for El<'_> {}
impl std::hash::Hash for El<'_> {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.id_.hash(h)
    }
}
impl std::fmt::Debug for El<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{}#{}>", self.tree().doc.tag(self.0.id_).unwrap_or("node"), self.0.id_.0)
    }
}

impl<'a> El<'a> {
    fn tree(self) -> &'a Tree<'a> {
        // SAFETY: `Tree::new` points every side at the boxed tree that owns it,
        // and `'a` is a borrow of that side, so the tree is alive and unmoved.
        unsafe { &*self.0.tree.cast::<Tree<'a>>() }
    }
    pub fn node_id(self) -> NodeId {
        self.0.id_
    }
    fn side(self) -> &'a Side {
        self.0
    }
    fn at(self, id: Option<NodeId>) -> Option<El<'a>> {
        id.map(|id| self.tree().el(id))
    }
    fn attr(self, name: &str) -> Option<&'a str> {
        self.tree().doc.attr(self.0.id_, name)
    }
    fn is_elem(self) -> bool {
        self.tree().doc.element(self.0.id_).is_some()
    }
}

impl<'a> TDocument for El<'a> {
    type ConcreteNode = El<'a>;
    fn as_node(&self) -> Self {
        *self
    }
    fn is_html_document(&self) -> bool {
        true
    }
    fn quirks_mode(&self) -> QuirksMode {
        QuirksMode::NoQuirks
    }
    fn shared_lock(&self) -> &SharedRwLock {
        &self.tree().lock
    }
}

impl NodeInfo for El<'_> {
    fn is_element(&self) -> bool {
        self.is_elem()
    }
    fn is_text_node(&self) -> bool {
        matches!(self.tree().doc.node(self.node_id()).data, NodeData::Text(_))
    }
}

impl<'a> TShadowRoot for El<'a> {
    type ConcreteNode = El<'a>;
    fn as_node(&self) -> Self {
        *self
    }
    fn host(&self) -> El<'a> {
        unreachable!("no shadow roots are ever handed out")
    }
    fn style_data<'b>(&self) -> Option<&'b style::stylist::CascadeData>
    where
        Self: 'b,
    {
        None
    }
}

impl<'a> TNode for El<'a> {
    type ConcreteElement = El<'a>;
    type ConcreteDocument = El<'a>;
    type ConcreteShadowRoot = El<'a>;

    fn parent_node(&self) -> Option<Self> {
        self.at(self.tree().doc.node(self.node_id()).parent)
    }
    fn first_child(&self) -> Option<Self> {
        self.at(self.tree().doc.node(self.node_id()).first_child)
    }
    fn last_child(&self) -> Option<Self> {
        self.at(self.tree().doc.node(self.node_id()).last_child)
    }
    fn prev_sibling(&self) -> Option<Self> {
        self.at(self.tree().doc.node(self.node_id()).prev)
    }
    fn next_sibling(&self) -> Option<Self> {
        self.at(self.tree().doc.node(self.node_id()).next)
    }
    fn owner_doc(&self) -> Self {
        self.tree().el(NodeId::DOCUMENT)
    }
    fn is_in_document(&self) -> bool {
        self.node_id() == NodeId::DOCUMENT || self.tree().doc.ancestors(self.node_id()).any(|a| a == NodeId::DOCUMENT)
    }
    fn traversal_parent(&self) -> Option<El<'a>> {
        self.parent_node().filter(|p| p.is_elem())
    }
    fn opaque(&self) -> OpaqueNode {
        OpaqueNode(self.node_id().0 as usize + 1)
    }
    fn debug_id(self) -> usize {
        self.node_id().0 as usize
    }
    fn as_element(&self) -> Option<El<'a>> {
        self.is_elem().then_some(*self)
    }
    fn as_document(&self) -> Option<Self> {
        (self.node_id() == NodeId::DOCUMENT).then_some(*self)
    }
    fn as_shadow_root(&self) -> Option<Self> {
        None
    }
}

impl SelectorElement for El<'_> {
    type Impl = SelectorImpl;

    fn opaque(&self) -> OpaqueElement {
        let p = std::ptr::NonNull::new((self.node_id().0 as usize + 1) as *mut ()).expect("non-zero");
        OpaqueElement::from_ptr(p)
    }
    fn parent_element(&self) -> Option<Self> {
        TNode::traversal_parent(self)
    }
    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }
    fn is_pseudo_element(&self) -> bool {
        false
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        std::iter::successors(self.prev_sibling(), |n| n.prev_sibling()).find(|n| n.is_elem())
    }
    fn next_sibling_element(&self) -> Option<Self> {
        std::iter::successors(self.next_sibling(), |n| n.next_sibling()).find(|n| n.is_elem())
    }
    fn first_element_child(&self) -> Option<Self> {
        std::iter::successors(self.first_child(), |n| n.next_sibling()).find(|n| n.is_elem())
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.side().ns == ns!(html)
    }
    fn has_local_name(&self, name: &LocalName) -> bool {
        self.side().local == *name
    }
    fn has_namespace(&self, ns: &Namespace) -> bool {
        self.side().ns == *ns
    }
    fn is_same_type(&self, o: &Self) -> bool {
        self.side().local == o.side().local && self.side().ns == o.side().ns
    }
    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&StyleNamespace>,
        local_name: &StyleLocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        // All attributes are stored in no namespace.
        if matches!(ns, NamespaceConstraint::Specific(n) if !n.0.is_empty()) {
            return false;
        }
        self.attr(&local_name.0).is_some_and(|v| operation.eval_str(v))
    }
    fn match_non_ts_pseudo_class(&self, pc: &NonTSPseudoClass, _: &mut MatchingContext<SelectorImpl>) -> bool {
        match *pc {
            NonTSPseudoClass::AnyLink | NonTSPseudoClass::Link => self.is_link(),
            NonTSPseudoClass::Hover => self.state().contains(ElementState::HOVER),
            NonTSPseudoClass::Active => self.state().contains(ElementState::ACTIVE),
            NonTSPseudoClass::Focus => self.state().contains(ElementState::FOCUS),
            NonTSPseudoClass::FocusVisible => self.state().contains(ElementState::FOCUSRING),
            NonTSPseudoClass::FocusWithin => self.state().contains(ElementState::FOCUS_WITHIN),
            NonTSPseudoClass::Checked => self.state().contains(ElementState::CHECKED),
            NonTSPseudoClass::Disabled => self.state().contains(ElementState::DISABLED),
            NonTSPseudoClass::Enabled => self.state().contains(ElementState::ENABLED),
            _ => false,
        }
    }
    fn match_pseudo_element(&self, _: &PseudoElement, _: &mut MatchingContext<SelectorImpl>) -> bool {
        true
    }
    fn apply_selector_flags(&self, flags: ElementSelectorFlags) {
        let own = flags.for_self();
        if !own.is_empty() {
            self.side().flags.fetch_or(own.bits(), Ordering::Relaxed);
        }
        let parent = flags.for_parent();
        if let Some(p) = self.parent_node().filter(|_| !parent.is_empty()) {
            p.side().flags.fetch_or(parent.bits(), Ordering::Relaxed);
        }
    }
    fn is_link(&self) -> bool {
        matches!(self.tree().doc.tag(self.node_id()), Some("a" | "area")) && self.attr("href").is_some()
    }
    fn is_html_slot_element(&self) -> bool {
        false
    }
    fn has_id(&self, id: &AtomIdent, case: CaseSensitivity) -> bool {
        self.side().id.as_ref().is_some_and(|own| case.eq(own.to_string().as_bytes(), id.0.to_string().as_bytes()))
    }
    fn has_class(&self, name: &AtomIdent, case: CaseSensitivity) -> bool {
        self.side().classes.iter().any(|c| match case {
            CaseSensitivity::CaseSensitive => *c == name.0,
            CaseSensitivity::AsciiCaseInsensitive => c.eq_ignore_ascii_case(&name.0),
        })
    }
    fn imported_part(&self, _: &AtomIdent) -> Option<AtomIdent> {
        None
    }
    fn is_part(&self, _: &AtomIdent) -> bool {
        false
    }
    fn is_empty(&self) -> bool {
        !self.tree().doc.children(self.node_id()).any(|c| match &self.tree().doc.node(c).data {
            NodeData::Element(_) => true,
            NodeData::Text(t) => !t.is_empty(),
            _ => false,
        })
    }
    fn is_root(&self) -> bool {
        self.tree().doc.node(self.node_id()).parent == Some(NodeId::DOCUMENT)
    }
    fn has_custom_state(&self, _: &AtomIdent) -> bool {
        false
    }
    fn add_element_unique_hashes(&self, filter: &mut BloomFilter) -> bool {
        each_relevant_element_hash(*self, |h| filter.insert_hash(h & BLOOM_HASH_MASK));
        true
    }
}

pub(crate) struct Children<'a>(Option<El<'a>>);
impl<'a> Iterator for Children<'a> {
    type Item = El<'a>;
    fn next(&mut self) -> Option<El<'a>> {
        let n = self.0?;
        self.0 = n.next_sibling();
        Some(n)
    }
}

impl<'a> TElement for El<'a> {
    type ConcreteNode = El<'a>;
    type TraversalChildrenIterator = Children<'a>;

    fn as_node(&self) -> Self {
        *self
    }
    fn implicit_scope_for_sheet_in_shadow_root(_: OpaqueElement, _: usize) -> Option<ImplicitScopeRoot> {
        None
    }
    fn traversal_children(&self) -> LayoutIterator<Children<'a>> {
        LayoutIterator(Children(self.first_child()))
    }
    fn is_html_element(&self) -> bool {
        self.side().ns == ns!(html)
    }
    fn is_mathml_element(&self) -> bool {
        self.side().ns == ns!(mathml)
    }
    fn is_svg_element(&self) -> bool {
        self.side().ns == ns!(svg)
    }
    fn style_attribute(&self) -> Option<ArcBorrow<'_, Locked<PropertyDeclarationBlock>>> {
        self.side().style_attr.as_ref().map(|a| a.borrow_arc())
    }
    fn state(&self) -> ElementState {
        let mut s = self.side().interaction;
        if matches!(self.tree().doc.tag(self.node_id()), Some("input" | "button" | "select" | "textarea" | "option")) {
            s |= if self.attr("disabled").is_some() { ElementState::DISABLED } else { ElementState::ENABLED };
        }
        if self.attr("checked").is_some() {
            s |= ElementState::CHECKED;
        }
        s
    }
    fn has_part_attr(&self) -> bool {
        false
    }
    fn exports_any_part(&self) -> bool {
        false
    }
    fn id(&self) -> Option<&Atom> {
        self.side().id.as_ref()
    }
    fn each_class<F: FnMut(&AtomIdent)>(&self, mut f: F) {
        for c in &self.side().classes {
            f(AtomIdent::cast(c));
        }
    }
    fn each_attr_name<F: FnMut(&StyleLocalName)>(&self, mut f: F) {
        for a in &self.side().attrs {
            f(style::values::GenericAtomIdent::cast(a));
        }
    }
    fn has_dirty_descendants(&self) -> bool {
        self.side().dirty.load(Ordering::Relaxed)
    }
    fn has_snapshot(&self) -> bool {
        false
    }
    fn handled_snapshot(&self) -> bool {
        false
    }
    unsafe fn set_handled_snapshot(&self) {}
    unsafe fn set_dirty_descendants(&self) {
        self.side().dirty.store(true, Ordering::Relaxed);
    }
    unsafe fn unset_dirty_descendants(&self) {
        self.side().dirty.store(false, Ordering::Relaxed);
    }
    fn store_children_to_process(&self, _: isize) {}
    fn did_process_child(&self) -> isize {
        0
    }
    unsafe fn ensure_data(&self) -> ElementDataMut<'_> {
        self.side().has_data.store(true, Ordering::Relaxed);
        self.side().data.borrow_mut()
    }
    unsafe fn clear_data(&self) {
        self.side().has_data.store(false, Ordering::Relaxed);
        *self.side().data.borrow_mut() = Default::default();
    }
    fn has_data(&self) -> bool {
        self.side().has_data.load(Ordering::Relaxed)
    }
    fn borrow_data(&self) -> Option<ElementDataRef<'_>> {
        self.has_data().then(|| self.side().data.borrow())
    }
    fn mutate_data(&self) -> Option<ElementDataMut<'_>> {
        self.has_data().then(|| self.side().data.borrow_mut())
    }
    fn skip_item_display_fixup(&self) -> bool {
        false
    }
    fn may_have_animations(&self) -> bool {
        false
    }
    fn set_may_have_animations(&self) {}
    fn has_animations(&self, _: &SharedStyleContext) -> bool {
        false
    }
    fn has_css_animations(&self, _: &SharedStyleContext, _: Option<PseudoElement>) -> bool {
        false
    }
    fn has_css_transitions(&self, _: &SharedStyleContext, _: Option<PseudoElement>) -> bool {
        false
    }
    fn animation_rule(&self, _: &SharedStyleContext) -> Option<Arc<Locked<PropertyDeclarationBlock>>> {
        None
    }
    fn transition_rule(&self, _: &SharedStyleContext) -> Option<Arc<Locked<PropertyDeclarationBlock>>> {
        None
    }
    fn shadow_root(&self) -> Option<Self> {
        None
    }
    fn containing_shadow(&self) -> Option<Self> {
        None
    }
    fn get_attr(&self, attr: &StyleLocalName, _: &StyleNamespace) -> Option<String> {
        self.attr(&attr.0).map(str::to_owned)
    }
    fn lang_attr(&self) -> Option<style::selector_parser::AttrValue> {
        None
    }
    fn match_element_lang(&self, _: Option<Option<style::selector_parser::AttrValue>>, _: &style::selector_parser::Lang) -> bool {
        false
    }
    fn is_html_document_body_element(&self) -> bool {
        self.tree().doc.tag(self.node_id()) == Some("body") && TNode::traversal_parent(self).is_some_and(|p| p.is_root())
    }
    fn synthesize_presentational_hints_for_legacy_attributes<'h, V>(&self, _: VisitedHandlingMode, hints: &mut V)
    where
        V: Push<ApplicableDeclarationBlock<'h>>,
        Self: 'h,
    {
        if let Some(block) = &self.side().hints {
            hints.push(ApplicableDeclarationBlock::from_declarations(
                StyleSourceBorrow::from_declarations(block.borrow_arc()),
                CascadeLevel::new(CascadeOrigin::PresHints),
                LayerOrder::root(),
            ));
        }
    }
    fn local_name(&self) -> &LocalName {
        &self.side().local
    }
    fn namespace(&self) -> &Namespace {
        &self.side().ns
    }
    fn query_container_size(&self, _: &style::values::specified::Display) -> euclid::default::Size2D<Option<app_units::Au>> {
        Default::default()
    }
    fn each_custom_state<F: FnMut(&AtomIdent)>(&self, _: F) {}
    fn has_selector_flags(&self, flags: ElementSelectorFlags) -> bool {
        self.side().flags.load(Ordering::Relaxed) & flags.bits() == flags.bits()
    }
    fn relative_selector_search_direction(&self) -> ElementSelectorFlags {
        let flags = ElementSelectorFlags::from_bits_truncate(self.side().flags.load(Ordering::Relaxed));
        [
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR_SIBLING,
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR,
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING,
        ]
        .into_iter()
        .find(|&f| flags.contains(f))
        .unwrap_or(ElementSelectorFlags::empty())
    }
    fn compute_layout_damage(_: &ComputedValues, _: &ComputedValues) -> RestyleDamage {
        // Layout is always redone in full.
        RestyleDamage::empty()
    }
}

/// A parsed selector list, for `querySelector` and friends.
pub struct Selectors(selectors::parser::SelectorList<SelectorImpl>);

/// `None` if the list is not a valid selector.
pub fn parse_selector_list(text: &str) -> Option<Selectors> {
    let url = style::stylesheets::UrlExtraData::from(url::Url::parse("about:blank").expect("valid"));
    SelectorParser::parse_author_origin_no_namespace(text, &url).ok().map(Selectors)
}

impl Selectors {
    fn matches_el(&self, el: El, cache: &mut selectors::context::SelectorCaches) -> bool {
        use selectors::matching::{MatchingForInvalidation, MatchingMode, NeedsSelectorFlags};
        let mut ctx = MatchingContext::new(
            MatchingMode::Normal,
            None,
            cache,
            QuirksMode::NoQuirks,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        selectors::matching::matches_selector_list(&self.0, el, &mut ctx)
    }

    pub fn matches(&self, doc: &Document, node: NodeId) -> bool {
        let tree = Tree::new(doc, SharedRwLock::new());
        doc.element(node).is_some() && self.matches_el(tree.el(node), &mut Default::default())
    }
}

/// `querySelectorAll` in document order, over the descendants of `root`.
pub fn query_all(doc: &Document, root: NodeId, selectors: &Selectors) -> Vec<NodeId> {
    let tree = Tree::new(doc, SharedRwLock::new());
    let mut cache = Default::default();
    doc.descendants(root)
        .filter(|&n| doc.element(n).is_some() && selectors.matches_el(tree.el(n), &mut cache))
        .collect()
}
