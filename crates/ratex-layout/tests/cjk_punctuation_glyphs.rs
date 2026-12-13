use ratex_layout::{layout, to_display_list, LayoutOptions};
use ratex_parser::parser::parse;
use ratex_types::display_item::DisplayItem;

fn glyphs(expr: &str) -> Vec<(String, char, f64)> {
    let ast = parse(expr).unwrap();
    let dl = to_display_list(&layout(&ast, &LayoutOptions::default()));
    dl.items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::GlyphPath {
                font, char_code, x, ..
            } => Some((font.clone(), char::from_u32(*char_code).unwrap(), *x)),
            _ => None,
        })
        .collect()
}

#[test]
fn cjk_brackets_use_cjk_font_and_do_not_overlap_neighbors() {
    let g = glyphs(r"【1】\sqrt{5}");
    let open = g.iter().find(|r| r.1 == '【').unwrap();
    let one = g.iter().find(|r| r.1 == '1').unwrap();
    let close = g.iter().find(|r| r.1 == '】').unwrap();
    assert_eq!(open.0, "CJK-Regular");
    assert_eq!(close.0, "CJK-Regular");
    assert!(one.2 - open.2 >= 0.99, "1 overlaps 【: {g:?}");
}

#[test]
fn circled_number_and_ideographic_comma_use_cjk_font() {
    for (expr, ch) in [(r"①\ was", '①'), ("x、y", '、'), ("※", '※')] {
        let g = glyphs(expr);
        let r = g.iter().find(|r| r.1 == ch).unwrap();
        assert_eq!(r.0, "CJK-Regular", "{expr}: {g:?}");
    }
}
