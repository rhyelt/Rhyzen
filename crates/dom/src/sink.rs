use crate::{Document, Element, NodeData, NodeId};
use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, ParseOpts, QualName, ns, parse_document, parse_fragment};
use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};

struct Sink {
    doc: RefCell<Document>,
    /// html5ever needs the qualified name of every element it created.
    names: RefCell<HashMap<NodeId, QualName>>,
    mathml_points: RefCell<HashSet<NodeId>>,
}

impl Sink {
    fn new(doc: Document) -> Self {
        Sink { doc: RefCell::new(doc), names: Default::default(), mathml_points: Default::default() }
    }
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Document;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Document {
        self.doc.into_inner()
    }
    fn parse_error(&self, _: Cow<'static, str>) {}
    fn get_document(&self) -> NodeId {
        NodeId::DOCUMENT
    }
    fn set_quirks_mode(&self, _: QuirksMode) {}
    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }
    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Ref<'a, QualName> {
        Ref::map(self.names.borrow(), |n| &n[target])
    }
    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        let attrs = attrs
            .into_iter()
            .map(|a| (Box::<str>::from(&*a.name.local), String::from(&*a.value)))
            .collect();
        let mut doc = self.doc.borrow_mut();
        let id = doc.create(NodeData::Element(Element { name: (&*name.local).into(), attrs }));
        if flags.template {
            doc.template_content(id);
        }
        if flags.mathml_annotation_xml_integration_point {
            self.mathml_points.borrow_mut().insert(id);
        }
        self.names.borrow_mut().insert(id, name);
        id
    }
    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.doc.borrow_mut().create(NodeData::Comment(String::from(&*text)))
    }
    fn create_pi(&self, _: StrTendril, _: StrTendril) -> NodeId {
        self.doc.borrow_mut().create(NodeData::Comment(String::new()))
    }
    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut doc = self.doc.borrow_mut();
        match child {
            NodeOrText::AppendNode(n) => {
                doc.append(*parent, n);
            }
            NodeOrText::AppendText(t) => {
                let merged = doc.node(*parent).last_child.is_some_and(|c| doc.append_text(c, &t));
                if !merged {
                    let n = doc.create_text(&*t);
                    doc.append(*parent, n);
                }
            }
        }
    }
    fn append_before_sibling(&self, sibling: &NodeId, child: NodeOrText<NodeId>) {
        let mut doc = self.doc.borrow_mut();
        let Some(parent) = doc.node(*sibling).parent else { return };
        match child {
            NodeOrText::AppendNode(n) => {
                doc.insert_before(parent, n, Some(*sibling));
            }
            NodeOrText::AppendText(t) => {
                let merged = doc.node(*sibling).prev.is_some_and(|c| doc.append_text(c, &t));
                if !merged {
                    let n = doc.create_text(&*t);
                    doc.insert_before(parent, n, Some(*sibling));
                }
            }
        }
    }
    fn append_based_on_parent_node(&self, element: &NodeId, prev: &NodeId, child: NodeOrText<NodeId>) {
        if self.doc.borrow().node(*element).parent.is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev, child);
        }
    }
    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {
        let mut doc = self.doc.borrow_mut();
        let n = doc.create(NodeData::Doctype);
        doc.append(NodeId::DOCUMENT, n);
    }
    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.doc.borrow_mut().template_content(*target)
    }
    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut doc = self.doc.borrow_mut();
        for a in attrs {
            if doc.attr(*target, &a.name.local).is_none() {
                doc.set_attr(*target, &a.name.local, &*a.value);
            }
        }
    }
    fn remove_from_parent(&self, target: &NodeId) {
        self.doc.borrow_mut().detach(*target);
    }
    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut doc = self.doc.borrow_mut();
        while let Some(c) = doc.node(*node).first_child {
            if !doc.append(*new_parent, c) {
                break;
            }
        }
    }
    fn is_mathml_annotation_xml_integration_point(&self, handle: &NodeId) -> bool {
        self.mathml_points.borrow().contains(handle)
    }
}

pub fn parse_html(html: &str) -> Document {
    parse_document(Sink::new(Document::default()), ParseOpts::default()).one(html)
}

/// Implements `innerHTML =`: parse `html` in the context of `target` and
/// replace its children. Scripts inserted this way are never executed.
pub fn parse_fragment_into(doc: &mut Document, target: NodeId, html: &str) {
    let context = doc.tag(target).unwrap_or("body").to_owned();
    let first_new = doc.len() as u32;
    let sink = Sink::new(std::mem::take(doc));
    let name = QualName::new(None, ns!(html), context.as_str().into());
    let parser = parse_fragment(sink, ParseOpts::default(), name, Vec::new(), false);
    *doc = parser.one(html);
    // The fragment algorithm puts results under a synthetic <html> root that is
    // appended to the document.
    let root = doc
        .children(NodeId::DOCUMENT)
        .find(|&c| c.0 >= first_new && doc.tag(c) == Some("html"));
    // A template's markup belongs to its contents, not to the element.
    let target = if context == "template" { doc.template_content(target) } else { target };
    while let Some(c) = doc.node(target).first_child {
        doc.detach(c);
    }
    if let Some(root) = root {
        while let Some(c) = doc.node(root).first_child {
            if !doc.append(target, c) {
                break;
            }
        }
        doc.detach(root);
    }
}
