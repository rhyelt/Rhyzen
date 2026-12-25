use crate::*;
use rz_dom::{NodeId, parse_html};

fn computed(html: &str, css: &str, id: &str) -> Style {
    let doc = parse_html(html);
    let mut styles = Styles::default();
    styles.add(css, None, "");
    let map = styles.compute(&doc, (1000.0, 800.0));
    (**map[doc.element_by_id(id).unwrap().0 as usize].as_ref().unwrap()).clone()
}

#[test]
fn specificity_order_and_important() {
    let s = computed(
        "<div class=c id=a style='width: 5px'></div>",
        "#a { color: red } .c { color: blue; width: 9px !important } div { color: green }",
        "a",
    );
    assert_eq!(s.color, Color::rgb(255, 0, 0));
    assert_eq!(s.width, Some(Len::px(9.0)));
    assert_eq!(s.display, Display::Block);
}

#[test]
fn inheritance_vars_calc_and_media() {
    let s = computed(
        "<div><span id=a>x</span></div>",
        ":root { --c: #0f0; --pad: 4px } div { font-size: 20px; color: var(--c) }
         span { padding: var(--pad) calc(1em + 2px); width: calc(100% - 10px); margin-left: var(--nope, 3px) }
         @media (max-width: 500px) { span { color: red } }
         @media (min-width: 500px) { span { font-weight: 700 } }",
        "a",
    );
    assert_eq!(s.color, Color::rgb(0, 255, 0));
    assert!(s.bold);
    assert_eq!(s.padding[1], Len::px(22.0));
    assert_eq!(s.width, Some(Len { px: -10.0, pct: 100.0 }));
    assert_eq!(s.margin[3], Some(Len::px(3.0)));
}

#[test]
fn ua_sheet_hints_and_hidden() {
    let s = computed("<body bgcolor='#ff0000'><p id=a>x</p>", "", "a");
    assert_eq!(s.margin[0], Some(Len::px(16.0)));
    let doc = parse_html("<div hidden id=a><b id=b>x</b></div>");
    let map = Styles::default().compute(&doc, (800.0, 600.0));
    assert_eq!(map[doc.element_by_id("a").unwrap().0 as usize].as_ref().unwrap().display, Display::None);
    assert!(map[doc.element_by_id("b").unwrap().0 as usize].is_none());
}

#[test]
fn restyles_after_mutation() {
    let mut doc = parse_html("<p id=a>x</p>");
    let a = doc.element_by_id("a").unwrap();
    let mut styles = Styles::default();
    styles.add(".on { color: #00f }", None, "");
    let before = styles.compute(&doc, (800.0, 600.0));
    doc.set_attr(a, "class", "on");
    let after = styles.compute(&doc, (800.0, 600.0));
    assert_eq!(before[a.0 as usize].as_ref().unwrap().color, Color::BLACK);
    assert_eq!(after[a.0 as usize].as_ref().unwrap().color, Color::rgb(0, 0, 255));
}

#[test]
fn selectors() {
    let doc = parse_html("<ul id=u><li class=x>1</li><li>2</li><li data-k='ab-c'>3</li></ul>");
    let count = |sel: &str| query_all(&doc, NodeId::DOCUMENT, &parse_selector_list(sel).unwrap()).len();
    assert_eq!(count("li"), 3);
    assert_eq!(count("#u > li.x"), 1);
    assert_eq!(count("li + li"), 2);
    assert_eq!(count("li:nth-child(2n+1)"), 2);
    assert_eq!(count("li:not(.x)"), 2);
    assert_eq!(count("[data-k|=ab], li:first-child"), 2);
    assert_eq!(count("body ul > li:last-child"), 1);
    assert!(parse_selector_list("> li").is_none());
}

#[test]
fn hostile_css_does_not_panic() {
    for css in ["{", "}}}}", "a{b:", "@media{", "p{width:calc(calc(calc(1px}", "p{color:#é1}", "p{--a:var(--a);width:var(--a)}", "@media screen {".repeat(2000).as_str()] {
        computed("<p id=a></p>", css, "a");
    }
}
