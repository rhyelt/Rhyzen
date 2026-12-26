//! Arena-backed DOM. Nodes are addressed by `NodeId`, an index into one `Vec`,
//! so tree walks are cache friendly and handles stay `Copy` (which also makes
//! them cheap to hand to JavaScript).
//!
//! Removed nodes are detached but not freed until the document is dropped.

mod sink;

pub use sink::{parse_fragment_into, parse_html};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

impl NodeId {
    pub const DOCUMENT: NodeId = NodeId(0);
    fn i(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone)]
pub struct Element {
    /// Lowercase for HTML elements.
    pub name: Box<str>,
    pub attrs: Vec<(Box<str>, String)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| &**n == name).map(|(_, v)| v.as_str())
    }
    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|x| x == class))
    }
}

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Fragment,
    Doctype,
    Comment(String),
    Text(String),
    Element(Element),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub data: NodeData,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev: Option<NodeId>,
    pub next: Option<NodeId>,
}

#[derive(Debug)]
pub struct Document {
    nodes: Vec<Node>,
    /// Bumped on every mutation; consumers use it to skip restyle and relayout.
    pub revision: u64,
    /// The contents of each `<template>`: a fragment outside the tree.
    templates: std::collections::HashMap<NodeId, NodeId>,
}

impl Default for Document {
    fn default() -> Self {
        let mut d = Document { nodes: Vec::with_capacity(256), revision: 0, templates: Default::default() };
        d.create(NodeData::Document);
        d
    }
}

impl Document {
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }
    pub fn contains(&self, id: NodeId) -> bool {
        id.i() < self.nodes.len()
    }
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.i()]
    }

    pub fn create(&mut self, data: NodeData) -> NodeId {
        let id = NodeId(u32::try_from(self.nodes.len()).expect("DOM node limit"));
        self.nodes.push(Node { data, parent: None, first_child: None, last_child: None, prev: None, next: None });
        id
    }
    /// The fragment holding a template's contents, made on first use.
    pub fn template_content(&mut self, template: NodeId) -> NodeId {
        if let Some(&content) = self.templates.get(&template) {
            return content;
        }
        let content = self.create(NodeData::Fragment);
        self.templates.insert(template, content);
        content
    }

    pub fn create_element(&mut self, name: &str) -> NodeId {
        self.create(NodeData::Element(Element { name: name.to_ascii_lowercase().into(), attrs: Vec::new() }))
    }
    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.create(NodeData::Text(text.into()))
    }

    pub fn element(&self, id: NodeId) -> Option<&Element> {
        match &self.node(id).data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|e| &*e.name)
    }
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.element(id)?.attr(name)
    }
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: impl Into<String>) {
        if let NodeData::Element(e) = &mut self.nodes[id.i()].data {
            let value = value.into();
            match e.attrs.iter_mut().find(|(n, _)| &**n == name) {
                Some(a) => a.1 = value,
                None => e.attrs.push((name.into(), value)),
            }
            self.revision += 1;
        }
    }
    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        if let NodeData::Element(e) = &mut self.nodes[id.i()].data {
            e.attrs.retain(|(n, _)| &**n != name);
            self.revision += 1;
        }
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.node(id).first_child, |c| self.node(*c).next)
    }
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.node(id).parent, |c| self.node(*c).parent)
    }
    /// Pre-order walk of the subtree below `root`, excluding `root`.
    pub fn descendants(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.node(root).first_child, move |&cur| {
            if let Some(c) = self.node(cur).first_child {
                return Some(c);
            }
            let mut n = cur;
            loop {
                if n == root {
                    return None;
                }
                if let Some(s) = self.node(n).next {
                    return Some(s);
                }
                n = self.node(n).parent?;
            }
        })
    }

    pub fn detach(&mut self, id: NodeId) {
        let Node { parent, prev, next, .. } = self.nodes[id.i()];
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.nodes[p.i()].next = next,
            None => self.nodes[parent.i()].first_child = next,
        }
        match next {
            Some(n) => self.nodes[n.i()].prev = prev,
            None => self.nodes[parent.i()].last_child = prev,
        }
        let n = &mut self.nodes[id.i()];
        (n.parent, n.prev, n.next) = (None, None, None);
        self.revision += 1;
    }

    /// Insert `child` into `parent` before `before` (or at the end).
    /// Fragments are dissolved into their children. Returns false if the move
    /// would create a cycle or `before` is not a child of `parent`.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        if child == parent || self.ancestors(parent).any(|a| a == child) || child == NodeId::DOCUMENT {
            return false;
        }
        if before.is_some_and(|b| self.node(b).parent != Some(parent)) {
            return false;
        }
        if matches!(self.node(child).data, NodeData::Fragment) {
            while let Some(c) = self.node(child).first_child {
                if !self.insert_before(parent, c, before) {
                    return false;
                }
            }
            return true;
        }
        if before == Some(child) {
            return true;
        }
        self.detach(child);
        let prev = match before {
            Some(b) => self.node(b).prev,
            None => self.node(parent).last_child,
        };
        match prev {
            Some(p) => self.nodes[p.i()].next = Some(child),
            None => self.nodes[parent.i()].first_child = Some(child),
        }
        match before {
            Some(b) => self.nodes[b.i()].prev = Some(child),
            None => self.nodes[parent.i()].last_child = Some(child),
        }
        let n = &mut self.nodes[child.i()];
        (n.parent, n.prev, n.next) = (Some(parent), prev, before);
        self.revision += 1;
        true
    }
    pub fn append(&mut self, parent: NodeId, child: NodeId) -> bool {
        self.insert_before(parent, child, None)
    }

    pub fn append_text(&mut self, id: NodeId, text: &str) -> bool {
        match &mut self.nodes[id.i()].data {
            NodeData::Text(t) => {
                t.push_str(text);
                self.revision += 1;
                true
            }
            _ => false,
        }
    }

    pub fn text_content(&self, id: NodeId) -> String {
        if let NodeData::Text(t) | NodeData::Comment(t) = &self.node(id).data {
            return t.clone();
        }
        let mut s = String::new();
        for n in self.descendants(id) {
            if let NodeData::Text(t) = &self.node(n).data {
                s.push_str(t);
            }
        }
        s
    }
    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        if let NodeData::Text(t) | NodeData::Comment(t) = &mut self.nodes[id.i()].data {
            *t = text.to_owned();
            self.revision += 1;
            return;
        }
        while let Some(c) = self.node(id).first_child {
            self.detach(c);
        }
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append(id, t);
        }
    }

    pub fn find_tag(&self, tag: &str) -> Option<NodeId> {
        self.descendants(NodeId::DOCUMENT).find(|&n| self.tag(n) == Some(tag))
    }
    pub fn element_by_id(&self, id: &str) -> Option<NodeId> {
        self.descendants(NodeId::DOCUMENT).find(|&n| self.attr(n, "id") == Some(id))
    }
    pub fn body(&self) -> Option<NodeId> {
        self.find_tag("body")
    }

    pub fn inner_html(&self, id: NodeId) -> String {
        let mut s = String::new();
        let id = self.templates.get(&id).copied().unwrap_or(id);
        for c in self.children(id) {
            self.serialize(c, &mut s);
        }
        s
    }
    /// The markup of a node including itself.
    pub fn outer_html(&self, id: NodeId) -> String {
        let mut s = String::new();
        self.serialize(id, &mut s);
        s
    }

    fn serialize(&self, id: NodeId, out: &mut String) {
        fn esc(s: &str, attr: bool, out: &mut String) {
            for c in s.chars() {
                match c {
                    '&' => out.push_str("&amp;"),
                    '<' if !attr => out.push_str("&lt;"),
                    '>' if !attr => out.push_str("&gt;"),
                    '"' if attr => out.push_str("&quot;"),
                    c => out.push(c),
                }
            }
        }
        match &self.node(id).data {
            NodeData::Text(t) => {
                let raw = self.node(id).parent.and_then(|p| self.tag(p)).is_some_and(|t| matches!(t, "script" | "style"));
                if raw { out.push_str(t) } else { esc(t, false, out) }
            }
            NodeData::Comment(t) => {
                out.push_str("<!--");
                out.push_str(t);
                out.push_str("-->");
            }
            NodeData::Element(e) => {
                out.push('<');
                out.push_str(&e.name);
                for (n, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(n);
                    out.push_str("=\"");
                    esc(v, true, out);
                    out.push('"');
                }
                out.push('>');
                if !matches!(&*e.name, "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "source" | "track" | "wbr") {
                    let inside = self.templates.get(&id).copied().unwrap_or(id);
                    for c in self.children(inside) {
                        self.serialize(c, out);
                    }
                    out.push_str("</");
                    out.push_str(&e.name);
                    out.push('>');
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_serializes() {
        let d = parse_html("<!doctype html><title>t</title><p id=a class='x y'>hi <b>there</p>");
        let p = d.element_by_id("a").unwrap();
        assert!(d.element(p).unwrap().has_class("y"));
        assert_eq!(d.text_content(p), "hi there");
        assert_eq!(d.inner_html(p), "hi <b>there</b>");
        let mut d = parse_html("<template id=t><i>in</i></template>");
        let t = d.element_by_id("t").unwrap();
        assert_eq!(d.inner_html(t), "<i>in</i>");
        assert!(d.children(t).next().is_none());
        parse_fragment_into(&mut d, t, "<td>cell</td>");
        assert_eq!(d.inner_html(t), "<td>cell</td>");
        assert!(d.body().is_some());
    }

    #[test]
    fn rejects_cycles_and_foreign_reference() {
        let mut d = Document::default();
        let a = d.create_element("div");
        let b = d.create_element("div");
        assert!(d.append(NodeId::DOCUMENT, a));
        assert!(d.append(a, b));
        assert!(!d.append(b, a));
        assert!(!d.append(a, a));
        assert!(!d.insert_before(b, d.node(a).first_child.unwrap(), Some(a)));
    }

    #[test]
    fn fragment_parse_replaces_children() {
        let mut d = parse_html("<div id=a>old</div>");
        let a = d.element_by_id("a").unwrap();
        parse_fragment_into(&mut d, a, "<span>new</span> text");
        assert_eq!(d.inner_html(a), "<span>new</span> text");
    }
}
