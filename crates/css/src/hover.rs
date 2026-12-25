//! Which elements can change the page's look by being hovered. Restyling on
//! every pointer move is wasted work when no `:hover` rule names the element.

use rz_dom::{Document, NodeId};

/// A necessary condition, taken from each compound selector holding `:hover`.
#[derive(Default)]
pub(crate) struct HoverRules {
    /// Some rule is too complex to narrow down, so every element counts.
    any: bool,
    ids: std::collections::HashSet<String>,
    classes: std::collections::HashSet<String>,
    tags: std::collections::HashSet<String>,
}

impl HoverRules {
    pub(crate) fn add_sheet(&mut self, css: &str) {
        let bytes = css.as_bytes();
        let escaped = |i: usize| bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1;
        for (at, _) in css.match_indices(":hover") {
            if escaped(at) {
                continue;
            }
            let start = (0..at)
                .rev()
                .find(|&i| b" \t\r\n>+~{},;(/".contains(&bytes[i]) && !escaped(i))
                .map_or(0, |i| i + 1);
            self.add_compound(&css[start..at]);
        }
    }

    fn add_compound(&mut self, compound: &str) {
        if compound.contains(['(', ')']) {
            self.any = true;
            return;
        }
        let head = compound.split('[').next().unwrap_or_default();
        if compound.contains(']') && head == compound {
            self.any = true;
            return;
        }
        // Split into `tag`, `.class` and `#id` parts, undoing simple escapes.
        let mut parts = vec![(' ', String::new())];
        let mut chars = head.chars();
        while let Some(c) = chars.next() {
            match c {
                '.' | '#' | ':' => parts.push((c, String::new())),
                '\\' => match chars.next() {
                    Some(n) if !n.is_ascii_hexdigit() => parts.last_mut().expect("never empty").1.push(n),
                    _ => {
                        self.any = true;
                        return;
                    }
                },
                _ => parts.last_mut().expect("never empty").1.push(c),
            }
        }
        let pick = |kind: char| parts.iter().find(|p| p.0 == kind && !p.1.is_empty()).map(|p| p.1.clone());
        if let Some(id) = pick('#') {
            self.ids.insert(id);
        } else if let Some(class) = pick('.') {
            self.classes.insert(class);
        } else if let Some(tag) = pick(' ').filter(|t| t != "*" && t != "&") {
            self.tags.insert(tag.to_ascii_lowercase());
        } else {
            self.any = true;
        }
    }

    pub(crate) fn matches(&self, doc: &Document, node: NodeId) -> bool {
        self.any
            || doc.tag(node).is_some_and(|t| self.tags.contains(t))
            || doc.attr(node, "id").is_some_and(|id| self.ids.contains(id))
            || doc.attr(node, "class").is_some_and(|c| c.split_ascii_whitespace().any(|c| self.classes.contains(c)))
    }
}

#[cfg(test)]
mod tests {
    use super::HoverRules;

    #[test]
    fn narrows_to_elements_named_by_hover_rules() {
        let mut r = HoverRules::default();
        r.add_sheet(r#"a:hover{} .menu:hover > ul{} #top:hover{} .hover\:x:hover{} b[title]:hover{}"#);
        assert!(!r.any);
        assert_eq!(r.tags, ["a".to_string(), "b".to_string()].into());
        assert_eq!(r.classes, ["menu".to_string(), "hover:x".to_string()].into());
        assert!(r.ids.contains("top"));
        r.add_sheet(".x .y :hover{}");
        assert!(r.any);
    }
}
