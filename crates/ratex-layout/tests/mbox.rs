use ratex_layout::{layout, to_display_list, validate_layout, LayoutOptions};
use ratex_parser::parser::parse;
use ratex_types::display_item::DisplayItem;

#[test]
fn mbox_in_subscript_keeps_text_style_size() {
    let opts = LayoutOptions::default();
    let mbox_ast = parse(r"x_{\mbox{max}}").unwrap();
    let text_ast = parse(r"x_{\text{max}}").unwrap();
    let mbox_box = layout(&mbox_ast, &opts);
    let text_box = layout(&text_ast, &opts);
    validate_layout(&mbox_box).unwrap();
    validate_layout(&text_box).unwrap();
    assert!(
        mbox_box.width > text_box.width,
        "expected \\mbox in subscript to stay larger than \\text: {} vs {}",
        mbox_box.width,
        text_box.width
    );
    assert!(
        mbox_box.depth >= text_box.depth,
        "expected \\mbox subscript depth >= \\text: {} vs {}",
        mbox_box.depth,
        text_box.depth
    );
}

#[test]
fn mbox_resets_enclosing_math_font() {
    let ast = parse(r"\mathbb{\mbox{if}}").unwrap();
    let lbox = layout(&ast, &LayoutOptions::default());
    validate_layout(&lbox).unwrap();
    let dl = to_display_list(&lbox);
    let fonts: Vec<&str> = dl
        .items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::GlyphPath { font, .. } => Some(font.as_str()),
            _ => None,
        })
        .collect();
    assert!(!fonts.is_empty(), "expected glyph items in display list");
    assert!(
        fonts.iter().all(|&f| f == "Main-Regular"),
        "expected \\mbox to reset \\mathbb to Main-Regular, got {fonts:?}"
    );
}

#[test]
fn mbox_renders_in_cases_environment() {
    let ast =
        parse(r"\begin{cases} 1 & \mbox{if } x \ge 0 \\ 0 & \mbox{otherwise} \end{cases}").unwrap();
    let lbox = layout(&ast, &LayoutOptions::default());
    validate_layout(&lbox).unwrap();
    let dl = to_display_list(&lbox);
    assert!(
        dl.items
            .iter()
            .any(|item| matches!(item, DisplayItem::GlyphPath { .. })),
        "expected rendered glyphs for cases with \\mbox"
    );
}
