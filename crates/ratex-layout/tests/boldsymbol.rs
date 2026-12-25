use ratex_layout::{layout, to_display_list, LayoutOptions};
use ratex_parser::parser::parse;
use ratex_types::display_item::DisplayItem;

fn fonts(source: &str) -> Vec<String> {
    let root = layout(&parse(source).unwrap(), &LayoutOptions::default());
    to_display_list(&root)
        .items
        .into_iter()
        .filter_map(|item| match item {
            DisplayItem::GlyphPath { font, .. } => Some(font),
            _ => None,
        })
        .collect()
}

#[test]
fn boldsymbol_uses_the_same_fonts_as_katex() {
    for command in [r"\boldsymbol", r"\bm"] {
        for symbol in ["x", "A", r"\alpha"] {
            let source = format!("{command}{{{symbol}}}");
            assert_eq!(fonts(&source), ["Math-BoldItalic"], "{source}");
        }
        for symbol in [
            "1",
            "+",
            "=",
            "(",
            r"\nabla",
            r"\partial",
            r"\infty",
            r"\le",
            r"\Gamma",
        ] {
            let source = format!("{command}{{{symbol}}}");
            assert_eq!(fonts(&source), ["Main-Bold"], "{source}");
        }
        // Main-Bold has no glyph for this one, so it stays regular.
        let source = format!(r"{command}{{\gtrsim}}");
        assert_eq!(fonts(&source), ["AMS-Regular"], "{source}");
    }
}
