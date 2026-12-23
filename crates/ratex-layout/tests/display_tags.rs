use ratex_layout::layout_box::BoxContent;
use ratex_layout::{
    layout, layout_display, layout_display_with_fallback_provider, to_display_list,
    validate_layout, DisplayLayout, LayoutBox, LayoutOptions,
};
use ratex_parser::parse;
use ratex_types::DisplayItem;

fn display(tex: &str) -> DisplayLayout {
    let result = layout_display(&parse(tex).unwrap(), &LayoutOptions::default());
    result.validate().unwrap();
    result
}

fn glyphs(b: &LayoutBox) -> String {
    to_display_list(b)
        .items
        .iter()
        .filter_map(|item| match item {
            DisplayItem::GlyphPath { char_code, .. } => char::from_u32(*char_code),
            _ => None,
        })
        .collect()
}

#[test]
fn trailing_tags_keep_text_style_and_leave_punctuation_in_the_body() {
    for (tex, expected) in [(r"x.\tag{A}", "(A)"), (r"x.\tag*{A}", "A")] {
        let result = display(tex);
        let compact = layout(&parse(tex).unwrap(), &LayoutOptions::default());
        assert_eq!(glyphs(&compact), format!("x.{expected}"));
        assert_eq!(glyphs(&result.body), "x.");
        assert_eq!(result.body.width, display("x.").body.width);
        assert_eq!(result.tags.len(), 1);
        assert_eq!(glyphs(&result.tags[0].layout), expected);
        assert_eq!(result.tags[0].baseline, 0.0);
    }
}

#[test]
fn detached_array_tags_leave_one_empty_slot_per_row() {
    let result = display(r"\begin{align}x&=1\\y&=2\notag\\z&=3\tag{B}\end{align}");
    let BoxContent::Array {
        cells, row_tags, ..
    } = &result.body.content
    else {
        panic!("expected an array body");
    };
    assert_eq!(row_tags.len(), cells.len());
    assert!(row_tags.iter().all(Option::is_none));
    assert!(result.tags.iter().map(|tag| tag.row).eq([0, 2]));
}

#[test]
fn array_tags_match_compact_baselines_after_skipped_rows_and_scaling() {
    let tex = r"\large\begin{align}x&=1\\y&=2\notag\\[4pt]z&=3\tag{B}\end{align}";
    let result = display(tex);
    let compact = layout(&parse(tex).unwrap(), &LayoutOptions::default());
    let width = result
        .tags
        .iter()
        .map(|t| t.layout.width)
        .fold(0., f64::max);
    assert!((compact.width - result.body.width - result.tag_gap - width).abs() < 1e-9);
    assert_eq!(result.tags.len(), 2);
    for (tag, (row, text)) in result.tags.iter().zip([(0, "(1)"), (2, "(B)")]) {
        assert_eq!(tag.row, row);
        assert_eq!(glyphs(&tag.layout), text);
        let y = to_display_list(&compact)
            .items
            .into_iter()
            .filter_map(|item| match item {
                DisplayItem::GlyphPath { char_code, y, .. } if char_code == '(' as u32 => Some(y),
                _ => None,
            })
            .nth(row / 2)
            .unwrap();
        assert!((y - compact.height - tag.baseline).abs() < 1e-9);
    }
}

#[test]
fn adjacent_and_nested_arrays_stay_compact() {
    let eq = r"\begin{equation}x\end{equation}";
    assert_eq!(display(eq).tags.len(), 1);
    for tex in [
        format!("{eq}{eq}"),
        format!(r"\frac{{{eq}}}{{2}}"),
        r"x\tag{A}\tag{B}".into(),
    ] {
        let result = display(&tex);
        assert!(result.tags.is_empty());
        let compact = layout(&parse(&tex).unwrap(), &LayoutOptions::default());
        assert_eq!(
            to_display_list(&result.body).items,
            to_display_list(&compact).items
        );
    }
}

#[test]
fn measurement_cache_and_style_are_shared() {
    let ast = parse(r"\color{red}\large\text{测}\tag*{测}").unwrap();
    let mut calls = 0;
    let result = layout_display_with_fallback_provider(&ast, &LayoutOptions::default(), |_| {
        calls += 1;
        None
    });
    assert_eq!(calls, 1);
    assert_eq!(glyphs(&result.body), "测");
    assert_eq!(
        to_display_list(&result.body).items,
        to_display_list(&result.tags[0].layout).items
    );
    assert!(result.tags[0].layout.width > 1.);
}

#[test]
fn detached_tags_share_the_output_limit() {
    let tex = r"\begin{array}{:c}\rule{1em}{12000em}\end{array}";
    let mut result = display(r"x\tag{A}");
    result.body = display(tex).body;
    result.tags[0].layout = display(tex).body;
    validate_layout(&result.body).unwrap();
    validate_layout(&result.tags[0].layout).unwrap();
    assert!(result.validate().is_err());
}
