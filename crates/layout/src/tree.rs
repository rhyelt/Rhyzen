//! The box tree: the DOM plus styles, with pseudo-elements and anonymous boxes.

use rz_css::{Display, Float, Position, Style, StyleMap, WhiteSpace};
use rz_dom::{Document, NodeData, NodeId};
use std::rc::Rc;

/// Bounds recursion on hostile documents.
pub const MAX_DEPTH: u32 = 160;
const MAX_BOXES: usize = 400_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    /// An element box, or an anonymous one.
    Element,
    Text,
    /// Content comes from outside CSS: images, form controls, canvas.
    Replaced,
    Break,
}

#[derive(Debug)]
pub struct Node {
    pub kind: Kind,
    /// The element hits and geometry are attributed to.
    pub dom: NodeId,
    pub style: Rc<Style>,
    pub text: String,
    pub children: Vec<usize>,
    pub anonymous: bool,
    /// A flex or grid item, which keeps its children's margins inside.
    pub item: bool,
}

pub fn out_of_flow(s: &Style) -> bool {
    matches!(s.position, Position::Absolute | Position::Fixed)
}

impl Node {
    /// Whether this box sits in a line.
    pub fn inline_level(&self) -> bool {
        match self.kind {
            Kind::Text | Kind::Break => true,
            _ => self.style.display == Display::Inline || self.style.inline_level,
        }
    }
    pub fn floating(&self) -> bool {
        self.style.float != Float::None || out_of_flow(&self.style)
    }
}

struct Tree<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    nodes: Vec<Node>,
}

fn is_replaced(tag: &str) -> bool {
    matches!(tag, "img" | "input" | "select" | "textarea" | "canvas" | "iframe" | "video" | "svg")
}

fn blank(n: &Node) -> bool {
    n.kind == Kind::Text
        && matches!(n.style.white_space, WhiteSpace::Normal | WhiteSpace::NoWrap)
        && n.text.chars().all(|c| c.is_ascii_whitespace())
}

/// Returns the boxes and the index of the root box.
pub fn build(doc: &Document, styles: &StyleMap) -> (Vec<Node>, Option<usize>) {
    let mut tree = Tree { doc, styles, nodes: Vec::new() };
    let root = doc.children(NodeId::DOCUMENT).find(|&n| doc.element(n).is_some());
    let root = root.and_then(|r| {
        let mut out = Vec::new();
        tree.add(r, &mut out, 0);
        out.first().copied()
    });
    for i in 0..tree.nodes.len() {
        if matches!(tree.nodes[i].style.display, Display::Flex | Display::Grid) {
            for c in tree.nodes[i].children.clone() {
                tree.nodes[c].item = true;
            }
        }
    }
    (tree.nodes, root)
}

impl Tree<'_> {
    fn push(&mut self, kind: Kind, dom: NodeId, style: Rc<Style>, text: String, children: Vec<usize>) -> usize {
        self.nodes.push(Node { kind, dom, style, text, children, anonymous: false, item: false });
        self.nodes.len() - 1
    }

    fn anonymous(&mut self, dom: NodeId, parent: &Style, display: Display, children: Vec<usize>) -> usize {
        let style = Rc::new(Style { display, ..Style::text_of(parent) });
        let i = self.push(Kind::Element, dom, style, String::new(), children);
        self.nodes[i].anonymous = true;
        i
    }

    /// Append the boxes `n` generates to `out`.
    fn add(&mut self, n: NodeId, out: &mut Vec<usize>, depth: u32) {
        if depth > MAX_DEPTH || self.nodes.len() > MAX_BOXES {
            return;
        }
        let Some(style) = self.styles.get(n.0 as usize).cloned().flatten() else { return };
        let doc = self.doc;
        if let NodeData::Text(text) = &doc.node(n).data {
            let dom = doc.node(n).parent.unwrap_or(n);
            out.push(self.push(Kind::Text, dom, style, text.to_string(), Vec::new()));
            return;
        }
        let Some(tag) = doc.tag(n) else { return };
        match style.display {
            Display::None => return,
            Display::Contents => {
                for c in doc.children(n) {
                    self.add(c, out, depth + 1);
                }
                return;
            }
            _ => {}
        }
        if tag == "br" {
            out.push(self.push(Kind::Break, n, style, String::new(), Vec::new()));
            return;
        }
        if is_replaced(tag) {
            let mut style = style;
            // Replaced boxes are never split across lines.
            if style.display == Display::Inline {
                style = Rc::new(Style { display: Display::InlineBlock, inline_level: true, ..(*style).clone() });
            }
            out.push(self.push(Kind::Replaced, n, style, String::new(), Vec::new()));
            return;
        }
        let mut children = Vec::new();
        self.generated(n, &style.before, &mut children);
        for c in doc.children(n) {
            self.add(c, &mut children, depth + 1);
        }
        self.generated(n, &style.after, &mut children);
        out.push(self.container(n, style, children));
    }

    fn generated(&mut self, dom: NodeId, pseudo: &Option<Box<(String, std::sync::Arc<Style>)>>, out: &mut Vec<usize>) {
        let Some((text, style)) = pseudo.as_deref() else { return };
        let style = Rc::new((**style).clone());
        let mut children = Vec::new();
        if !text.is_empty() {
            let inherited = Rc::new(Style::text_of(&style));
            children.push(self.push(Kind::Text, dom, inherited, text.clone(), Vec::new()));
        }
        let index = self.container(dom, style, children);
        self.nodes[index].anonymous = true;
        out.push(index);
    }

    /// Make the box for an element, wrapping its children as its display type requires.
    fn container(&mut self, dom: NodeId, mut style: Rc<Style>, mut children: Vec<usize>) -> usize {
        match style.display {
            Display::Flex | Display::Grid => children = self.items(dom, &style, children),
            // A table holds captions, row groups and rows; anything else becomes a row.
            Display::Table => {
                children = self.wrap_runs(dom, &style, children, Display::TableRow, |d| {
                    matches!(d, Display::TableRow | Display::TableRowGroup | Display::TableCaption)
                })
            }
            Display::TableRowGroup => children = self.wrap_runs(dom, &style, children, Display::TableRow, |d| d == Display::TableRow),
            Display::TableRow => children = self.wrap_runs(dom, &style, children, Display::TableCell, |d| d == Display::TableCell),
            Display::Inline => {
                // An inline box holding blocks is laid out as a block.
                if children.iter().any(|&c| !self.nodes[c].inline_level() && !self.nodes[c].floating()) {
                    style = Rc::new(Style { display: Display::Block, ..(*style).clone() });
                    children = self.blocks(dom, &style, children);
                }
            }
            _ => children = self.blocks(dom, &style, children),
        }
        self.push(Kind::Element, dom, style, String::new(), children)
    }

    /// In a block container holding both, wrap inline runs in anonymous blocks.
    fn blocks(&mut self, dom: NodeId, style: &Style, children: Vec<usize>) -> Vec<usize> {
        let is_block = |n: &Node| !n.inline_level() && !n.floating();
        if !children.iter().any(|&c| is_block(&self.nodes[c])) {
            return children;
        }
        let (mut out, mut run) = (Vec::new(), Vec::new());
        for c in children {
            if is_block(&self.nodes[c]) {
                self.close_run(dom, style, &mut run, &mut out);
                out.push(c);
            } else {
                run.push(c);
            }
        }
        self.close_run(dom, style, &mut run, &mut out);
        out
    }

    fn close_run(&mut self, dom: NodeId, style: &Style, run: &mut Vec<usize>, out: &mut Vec<usize>) {
        let children = std::mem::take(run);
        let nodes = &self.nodes;
        if children.iter().all(|&c| blank(&nodes[c]) || nodes[c].floating()) {
            // Floats and positioned boxes between blocks stay block children.
            out.extend(children.into_iter().filter(|&c| !blank(&nodes[c])));
        } else {
            out.push(self.anonymous(dom, style, Display::Block, children));
        }
    }

    /// Flex and grid children are all blocks; bare text is wrapped.
    fn items(&mut self, dom: NodeId, style: &Style, children: Vec<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        for c in children {
            let n = &mut self.nodes[c];
            match n.kind {
                Kind::Text if n.text.chars().all(|c| c.is_ascii_whitespace()) => {}
                Kind::Text => out.push(self.anonymous(dom, style, Display::Block, vec![c])),
                Kind::Break => {}
                _ => {
                    let inline = matches!(n.style.display, Display::Inline | Display::InlineBlock);
                    if inline || n.style.inline_level || n.style.float != Float::None {
                        let mut s = (*n.style).clone();
                        if inline {
                            s.display = Display::Block;
                        }
                        s.inline_level = false;
                        s.float = Float::None;
                        n.style = Rc::new(s);
                    }
                    out.push(c);
                }
            }
        }
        out
    }

    /// Wrap consecutive children not satisfying `keep` in an anonymous box.
    fn wrap_runs(&mut self, dom: NodeId, style: &Style, children: Vec<usize>, wrapper: Display, keep: fn(Display) -> bool) -> Vec<usize> {
        let (mut out, mut run) = (Vec::new(), Vec::new());
        for c in children {
            let n = &self.nodes[c];
            if blank(n) {
                continue;
            }
            if n.kind == Kind::Element && keep(n.style.display) || out_of_flow(&n.style) {
                self.wrap(dom, style, wrapper, &mut run, &mut out);
                out.push(c);
            } else {
                run.push(c);
            }
        }
        self.wrap(dom, style, wrapper, &mut run, &mut out);
        out
    }

    fn wrap(&mut self, dom: NodeId, style: &Style, display: Display, run: &mut Vec<usize>, out: &mut Vec<usize>) {
        if run.is_empty() {
            return;
        }
        let mut children = std::mem::take(run);
        children = match display {
            Display::TableRow => self.wrap_runs(dom, style, children, Display::TableCell, |d| d == Display::TableCell),
            _ => self.blocks(dom, style, children),
        };
        out.push(self.anonymous(dom, style, display, children));
    }
}
