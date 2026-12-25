use crate::*;
use rz_css::Styles;
use rz_dom::parse_html;

fn run(html: &str, css: &str, width: f32) -> (rz_dom::Document, DisplayList) {
    let doc = parse_html(html);
    let mut styles = Styles::default();
    styles.add("html,body{margin:0;padding:0}", None, "");
    styles.add(css, None, "");
    let map = styles.compute(&doc, (width, 600.0));
    let mut fonts = Fonts::system().unwrap();
    let images = HashMap::new();
    let list = layout(&Input { doc: &doc, styles: &map, viewport: (width, 600.0), images: &images, urls: &HashMap::new(), scrolls: &HashMap::new() }, &mut fonts);
    (doc, list)
}

fn rect(doc: &rz_dom::Document, list: &DisplayList, id: &str) -> Rect {
    let n = doc.element_by_id(id).unwrap();
    list.boxes.iter().find(|b| b.1 == n).unwrap().0
}

#[test]
fn block_stacking_auto_margins_and_collapsing() {
    let (d, l) = run(
        "<div id=a></div><div id=b></div>",
        "div{height:10px} #a{margin-bottom:20px} #b{margin:5px auto 0; width:50%}",
        400.0,
    );
    assert_eq!(rect(&d, &l, "a"), Rect { x: 0.0, y: 0.0, w: 400.0, h: 10.0 });
    assert_eq!(rect(&d, &l, "b"), Rect { x: 100.0, y: 30.0, w: 200.0, h: 10.0 });
}

#[test]
fn flex_grow_and_justify() {
    let (d, l) = run(
        "<div class=f><div id=a></div><div id=b></div></div><div class=c><div id=x></div></div>",
        ".f{display:flex;gap:10px} .f div{flex:1;height:20px} .c{display:flex;justify-content:center} #x{width:100px;height:5px}",
        410.0,
    );
    assert_eq!(rect(&d, &l, "a").w, 200.0);
    assert_eq!(rect(&d, &l, "b").x, 210.0);
    assert_eq!(rect(&d, &l, "x"), Rect { x: 155.0, y: 20.0, w: 100.0, h: 5.0 });
}

#[test]
fn lines_wrap_and_hit_test_finds_links() {
    let (d, l) = run("<p id=p>aaaa bbbb cccc dddd <a id=a href=x>link</a></p>", "p{margin:0;width:60px}", 800.0);
    let p = rect(&d, &l, "p");
    assert!(p.h > 60.0, "{p:?}");
    let a = rect(&d, &l, "a");
    assert_eq!(l.hit(a.x + 1.0, a.y + 1.0), d.element_by_id("a"));
}

#[test]
fn table_columns_and_absolute_position() {
    let (d, l) = run(
        "<table><tr><td id=a>x</td><td id=b>x</td></tr></table><div id=r><div id=abs></div></div>",
        "table{width:300px;margin:0;border-spacing:0} td{padding:0} #r{position:relative;margin-left:50px;height:40px}
         #abs{position:absolute;right:0;top:4px;width:10px;height:10px}",
        400.0,
    );
    assert_eq!(rect(&d, &l, "b").x, 150.0);
    assert_eq!(rect(&d, &l, "abs").x, 390.0);
}

#[test]
fn deeply_nested_documents_do_not_overflow() {
    let html = "<div>".repeat(3000);
    let t = std::thread::Builder::new().stack_size(16 << 20).spawn(move || run(&html, "", 100.0).1.height);
    t.unwrap().join().unwrap();
}

#[test]
fn text_wraps_beside_floats_and_clear_moves_below() {
    let (d, l) = run(
        "<div id=f></div><p id=p>aa bb cc <span id=s>dd</span></p><div id=c></div>",
        "#f{float:left;width:100px;height:50px} p{margin:0} #c{clear:both;height:5px}",
        400.0,
    );
    assert_eq!(rect(&d, &l, "f"), Rect { x: 0.0, y: 0.0, w: 100.0, h: 50.0 });
    assert_eq!(rect(&d, &l, "p").y, 0.0);
    assert!(rect(&d, &l, "s").x >= 100.0);
    assert_eq!(rect(&d, &l, "c").y, 50.0);
}

#[test]
fn margins_collapse_through_parents() {
    let (d, l) = run("<div id=o><p id=p>x</p></div><div id=n></div>", "p{margin:30px 0;height:10px} #n{height:1px}", 200.0);
    assert_eq!(rect(&d, &l, "o"), Rect { x: 0.0, y: 30.0, w: 200.0, h: 10.0 });
    assert_eq!(rect(&d, &l, "n").y, 70.0);
}

#[test]
fn grid_template_areas_and_fr() {
    let (d, l) = run(
        "<div id=g><div id=m></div><div id=s></div><div id=h></div></div>",
        "#g{display:grid;grid-template-columns:100px 1fr;grid-template-areas:'h h' 's m';column-gap:10px}
         #h{grid-area:h;height:20px} #s{grid-area:s;height:30px} #m{grid-area:m}",
        410.0,
    );
    assert_eq!(rect(&d, &l, "h"), Rect { x: 0.0, y: 0.0, w: 410.0, h: 20.0 });
    assert_eq!(rect(&d, &l, "s"), Rect { x: 0.0, y: 20.0, w: 100.0, h: 30.0 });
    assert_eq!(rect(&d, &l, "m"), Rect { x: 110.0, y: 20.0, w: 300.0, h: 30.0 });
}

#[test]
fn pseudo_elements_generate_boxes() {
    let (d, l) = run("<div id=a></div>", "#a::before{content:'';display:block;height:7px}", 100.0);
    assert_eq!(rect(&d, &l, "a").h, 7.0);
}

#[test]
fn z_index_orders_painting_and_hits() {
    let (d, l) = run(
        "<div id=top></div><div id=under></div>",
        "div{position:absolute;left:0;top:0;width:10px;height:10px} #top{z-index:2} #under{z-index:1}",
        100.0,
    );
    assert_eq!(l.hit(5.0, 5.0), d.element_by_id("top"));
}

#[test]
fn center_element_centres_tables_but_not_their_text() {
    let (d, l) = run("<center><table width=100><tr><td id=c><span id=s>x</span></td></tr></table></center>", "table{border-spacing:0} td{padding:0}", 300.0);
    assert_eq!(rect(&d, &l, "c").x, 100.0);
    assert_eq!(rect(&d, &l, "s").x, 100.0);
}

#[test]
fn gradient_stops_are_spread_evenly() {
    let c = |r| rz_css::Color { r, g: 0, b: 0, a: 255 };
    let placed = crate::gradient::place(&[(c(1), None), (c(2), None), (c(3), Some(rz_css::Len::px(80.0))), (c(4), None)], 100.0);
    let offsets: Vec<f32> = placed.iter().map(|p| p.0).collect();
    assert_eq!(offsets, [0.0, 0.4, 0.8, 1.0]);
}

#[test]
fn flex_items_keep_negative_child_margins_inside() {
    let (d, l) = run(
        "<div class=f id=f><div><div id=c></div></div></div>",
        ".f{display:flex} #c{padding:20px 0;margin:-20px 0;width:10px;height:28px}",
        300.0,
    );
    assert_eq!(rect(&d, &l, "f").h, 28.0);
    assert_eq!(rect(&d, &l, "c").y, -20.0);
}

#[test]
fn overflowing_boxes_report_how_far_they_scroll() {
    let (d, l) = run("<div id=s><div></div></div>", "#s{height:50px;overflow:auto} #s div{height:120px}", 300.0);
    assert_eq!(l.scrollers.len(), 1);
    assert_eq!((l.scrollers[0].node, l.scrollers[0].max), (d.element_by_id("s").unwrap(), 70.0));
}

#[test]
fn hebrew_words_read_right_to_left() {
    let (_, l) = run("<p>\u{5d0}\u{5d0} \u{5d1}\u{5d1}\u{5d1}\u{5d1}</p>", "p{margin:0}", 400.0);
    let widths: Vec<(f32, usize)> = l.items.iter().filter_map(|i| match i { Item::Text { rect, glyphs, .. } => Some((rect.x, glyphs.len())), _ => None }).collect();
    let x = |n| widths.iter().find(|w| w.1 == n).unwrap().0;
    assert!(x(4) < x(2), "{widths:?}");
}

#[test]
fn fixed_table_layout_ignores_long_content() {
    let (d, l) = run(
        "<table><tr><td id=a>x</td><td id=b>y</td></tr><tr><td></td><td>averyveryveryveryveryveryveryverylongwordthatcannotbreakatall</td></tr></table>",
        "table{table-layout:fixed;width:200px;border-spacing:0} td{padding:0} #a{width:50px}",
        400.0,
    );
    assert_eq!(rect(&d, &l, "a").w, 50.0);
    assert_eq!(rect(&d, &l, "b").w, 150.0);
}
