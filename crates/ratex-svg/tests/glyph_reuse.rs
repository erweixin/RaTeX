#![cfg(feature = "standalone")]

use ratex_layout::{layout, to_display_list, LayoutOptions};
use ratex_parser::parser::parse;
use ratex_svg::{render_to_svg, render_to_svg_with_color_syntax, SvgColorSyntax, SvgOptions};
use ratex_types::{
    color::Color,
    display_item::{DisplayItem, DisplayList},
};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::roxmltree::Document;

fn options() -> SvgOptions {
    SvgOptions {
        font_size: 20.0,
        embed_glyphs: true,
        font_dir: concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts").into(),
        ..Default::default()
    }
}

fn render(formula: &str) -> String {
    let ast = parse(formula).unwrap();
    let list = to_display_list(&layout(&ast, &LayoutOptions::default()));
    render_to_svg(&list, &options())
}

#[test]
fn singletons_and_short_dash_runs_stay_inline() {
    for formula in ["E=mc^2", r"\text{––}", r"\text{–––––}"] {
        let svg = render(formula);
        assert!(svg.contains("<path "));
        assert!(!svg.contains("<defs>"));
        assert!(!svg.contains("<use "));
        assert!(!svg.contains("xmlns:xlink"));
    }
}

#[test]
fn long_sum_has_two_local_outlines_and_stays_compact() {
    let svg = render(&vec!["x"; 1300].join("+"));
    // The original absolute paths occupied over 4 MB at this size.
    assert!(svg.len() < 400_000, "{} bytes", svg.len());
    let doc = Document::parse(&svg).unwrap();
    let defs = doc.root_element().first_element_child().unwrap();
    assert!(defs.has_tag_name("defs"));
    let ids: Vec<_> = defs
        .children()
        .filter(|n| n.has_tag_name("path"))
        .map(|n| n.attribute("id").unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let mut counts = [0; 2];
    for node in doc.descendants().filter(|n| n.has_tag_name("use")) {
        let href = node.attribute("href").unwrap();
        assert_eq!(
            node.attribute(("http://www.w3.org/1999/xlink", "href")),
            Some(href)
        );
        let id = href.strip_prefix('#').unwrap();
        let index = ids.iter().position(|&defined| defined == id).unwrap();
        counts[index] += 1;
    }
    counts.sort();
    assert_eq!(counts, [1299, 1300]);
}

#[test]
fn references_preserve_paint_order_around_rules_and_images() {
    let check = |formula, middle| {
        let svg = render(formula);
        let doc = Document::parse(&svg).unwrap();
        let tags: Vec<_> = doc
            .root_element()
            .children()
            .filter(|n| n.is_element())
            .map(|n| n.tag_name().name())
            .collect();
        assert_eq!(tags, ["defs", "use", middle, "use"]);
    };
    check(r"x\rule{1em}{1em}x", "rect");
    if ratex_unicode_font::emoji_png_raster_for_char('😀', 20.0).is_some() {
        check(r"x\text{😀}x", "image");
    }
}

#[test]
fn shared_outlines_preserve_font_scale_and_opacity() {
    let glyph = |font: &str, x, scale, color| DisplayItem::GlyphPath {
        x,
        y: 0.8,
        scale,
        font: font.into(),
        char_code: b'x' as u32,
        color,
    };
    let list = DisplayList {
        items: vec![
            glyph("Math-Italic", 0.0, 1.0, Color::BLACK),
            glyph("Main-Regular", 1.0, 1.0, Color::BLACK),
            glyph("Math-Italic", 2.0, 0.5, Color::new(1.0, 0.0, 0.0, 0.5)),
        ],
        width: 3.0,
        height: 1.0,
        depth: 0.0,
    };
    let opts = SvgOptions {
        font_size: 120.0,
        padding: 0.0,
        ..options()
    };
    let render = || render_to_svg_with_color_syntax(&list, &opts, SvgColorSyntax::Rgb);
    let svg = render();
    assert_eq!(svg, render());
    let doc = Document::parse(&svg).unwrap();
    let root = doc.root_element();
    let mut uses = root.children().filter(|n| n.has_tag_name("use"));
    let black = uses.next().unwrap();
    let red = uses.next().unwrap();
    assert!(uses.next().is_none());
    assert_eq!(
        root.children().filter(|n| n.has_tag_name("path")).count(),
        1
    );
    assert_eq!(black.attribute("href"), red.attribute("href"));
    assert_eq!(
        red.attribute("transform"),
        Some("translate(240 96) scale(0.06)")
    );
    assert_eq!(red.attribute("fill-opacity"), Some("0.5"));

    // Check peak coverage in the last of three equal cells so antialiased
    // edges of an opaque glyph cannot pass.
    let tree = resvg::usvg::Tree::from_str(&svg, &Default::default()).unwrap();
    let size = tree.size().to_int_size();
    let width = size.width() as usize;
    let mut pixels = Pixmap::new(size.width(), size.height()).unwrap();
    resvg::render(&tree, Transform::identity(), &mut pixels.as_mut());
    let peak = pixels
        .pixels()
        .chunks_exact(width)
        .flat_map(|row| &row[2 * width / 3..])
        .max_by_key(|p| p.alpha())
        .unwrap();
    assert!((127..=128).contains(&peak.alpha()));
    assert_eq!(
        (peak.red(), peak.green(), peak.blue()),
        (peak.alpha(), 0, 0)
    );
}
