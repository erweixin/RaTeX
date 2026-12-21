use std::{collections::HashMap, sync::Arc};

use ratex_layout::{
    layout, layout_with_fallback_metrics, layout_with_fallback_provider, to_display_list,
    validate_layout, FallbackGlyphMetrics, LayoutBox, LayoutOptions,
};
use ratex_parser::parse;
use ratex_types::{color::Color, math_style::MathStyle, DisplayItem};

fn metrics() -> Arc<HashMap<char, FallbackGlyphMetrics>> {
    Arc::new(HashMap::from([
        (
            'ш',
            FallbackGlyphMetrics {
                width: 0.82,
                height: 0.53,
                depth: 0.12,
            },
        ),
        (
            'і',
            FallbackGlyphMetrics {
                width: 0.27,
                height: 0.74,
                depth: 0.0,
            },
        ),
    ]))
}

fn output(tree: &LayoutBox) -> serde_json::Value {
    validate_layout(tree).unwrap();
    serde_json::to_value(to_display_list(tree)).unwrap()
}

#[test]
fn measured_metrics_replace_only_missing_glyphs() {
    let options = LayoutOptions::default();
    let metrics = metrics();
    let ast = parse(r"\text{ш}").unwrap();
    let measured = layout_with_fallback_metrics(&ast, &options, metrics.clone());
    assert!((layout(&ast, &options).width - 0.5).abs() < 1e-9);
    assert!((measured.width - 0.82).abs() < 1e-9);
    assert!((measured.height - 0.53).abs() < 1e-9);
    assert!((measured.depth - 0.12).abs() < 1e-9);
    let pair = parse(r"\text{ші}").unwrap();
    assert!(
        (layout_with_fallback_metrics(&pair, &options, metrics.clone()).width - 1.09).abs() < 1e-9
    );

    let mut with_katex = (*metrics).clone();
    with_katex.insert(
        'x',
        FallbackGlyphMetrics {
            width: 3.0,
            height: 3.0,
            depth: 3.0,
        },
    );
    // Neither a KaTeX glyph nor an unlisted fallback glyph may be overridden.
    for source in ["x", r"\text{x}", r"\text{Ж}"] {
        let ast = parse(source).unwrap();
        assert_eq!(
            output(&layout_with_fallback_metrics(
                &ast,
                &options,
                Arc::new(with_katex.clone())
            )),
            output(&layout(&ast, &options)),
            "{source}",
        );
    }
}

#[test]
fn empty_map_and_provider_misses_match_legacy_layout_across_contexts() {
    let empty = Arc::new(HashMap::new());
    for style in [
        MathStyle::Display,
        MathStyle::Text,
        MathStyle::Script,
        MathStyle::ScriptScript,
    ] {
        let options = LayoutOptions::default()
            .with_style(style)
            .with_color(Color::new(0.2, 0.3, 0.4, 0.8))
            .with_inter_glyph_kern(0.03);
        for source in [
            "",
            r"\text{шіЖ} + x^2",
            r"\frac{\text{ш}}{\sqrt{y}}",
            r"\left(\text{ш}\middle|\left(x\middle|y\right)\right)",
            r"\left【1\middle、2\right】",
            r#"\char"2211 1"#,
            r"\verb|Ж|\operatorname{①}",
            r"\begin{array}{c:c}\text{ш}&x\\y&\Huge z\end{array}",
            r"\pmb{\textcolor{red}{\text{ш}}}",
        ] {
            let ast = parse(source).unwrap();
            let expected = output(&layout(&ast, &options));
            assert_eq!(
                output(&layout_with_fallback_metrics(&ast, &options, empty.clone())),
                expected,
                "{style:?}: {source}",
            );
            assert_eq!(
                output(&layout_with_fallback_provider(&ast, &options, |_| None)),
                expected,
                "{style:?}: {source}",
            );
        }
    }
}

#[test]
fn metrics_survive_groups_color_style_and_explicit_size_changes() {
    let options = LayoutOptions::default();
    let metrics = metrics();
    for (source, scale) in [
        (r"{{\text{ш}}}", 1.0),
        (r"\textcolor{red}{\text{ш}}", 1.0),
        (r"{\scriptstyle\text{ш}}", 0.7),
        (r"{\scriptscriptstyle\text{ш}}", 0.5),
        (r"{\Huge\textcolor{blue}{\text{ш}}}", 2.488),
        (r"{\Huge{\tiny\text{ш}}}", 0.5),
    ] {
        let tree = layout_with_fallback_metrics(&parse(source).unwrap(), &options, metrics.clone());
        validate_layout(&tree).unwrap();
        assert!(
            (tree.width - 0.82 * scale).abs() < 1e-9,
            "{source}: {}",
            tree.width
        );
        assert!(
            (tree.height - 0.53 * scale).abs() < 1e-9,
            "{source}: {}",
            tree.height
        );
        assert!(
            (tree.depth - 0.12 * scale).abs() < 1e-9,
            "{source}: {}",
            tree.depth
        );
    }
}

#[test]
fn separate_calls_do_not_retain_metrics_or_change_legacy_output() {
    let options = LayoutOptions::default();
    let ast = parse(r"\left(\text{ш}\middle|\frac{\text{ш}}{x}\right)").unwrap();
    let baseline = output(&layout(&ast, &options));
    let metrics = metrics();
    let measured = output(&layout_with_fallback_metrics(
        &ast,
        &options,
        metrics.clone(),
    ));
    assert_ne!(measured, baseline);
    assert_eq!(Arc::strong_count(&metrics), 1);
    assert_eq!(output(&layout(&ast, &options)), baseline);
    let mut larger = (*metrics).clone();
    larger.get_mut(&'ш').unwrap().height = 3.0;
    assert_ne!(
        output(&layout_with_fallback_metrics(
            &ast,
            &options,
            Arc::new(larger)
        )),
        measured,
    );
    assert_eq!(
        output(&layout_with_fallback_metrics(&ast, &options, metrics)),
        measured
    );
}

fn measured(width: f64) -> FallbackGlyphMetrics {
    FallbackGlyphMetrics {
        width,
        height: 0.8,
        depth: 0.1,
    }
}

#[track_caller]
fn glyph_x(item: &DisplayItem, ch: char, face: &str) -> f64 {
    let DisplayItem::GlyphPath {
        char_code, font, x, ..
    } = item
    else {
        panic!("expected glyph {ch}, got {item:?}");
    };
    assert_eq!(*char_code, ch as u32);
    assert_eq!(font, face);
    *x
}

#[test]
fn provider_selects_unicode_fallback_independently_of_width() {
    let options = LayoutOptions::default();
    // Keep a narrow default character even if circled numbers default to CJK.
    for symbol in ['①', 'Ж'] {
        let ast = parse(&format!(r"{symbol}1\text{{{symbol}}}")).unwrap();
        for width in [0.0, 0.46, 1.23] {
            let mut calls = Vec::new();
            let tree = layout_with_fallback_provider(&ast, &options, |ch| {
                calls.push(ch);
                Some(measured(width))
            });
            assert_eq!(calls, [symbol]);
            validate_layout(&tree).unwrap();
            let items = to_display_list(&tree).items;
            glyph_x(&items[0], symbol, "CJK-Regular");
            assert!((glyph_x(&items[1], '1', "Main-Regular") - width).abs() < 1e-9);
            glyph_x(&items[2], symbol, "CJK-Regular");
        }
    }
}

#[test]
fn provider_caches_misses_and_preserves_default_output() {
    let ast = parse(r"\left(中①\middle|\text{中①}x^2\right)").unwrap();
    let options = LayoutOptions::default();
    let mut calls = Vec::new();
    let tree = layout_with_fallback_provider(&ast, &options, |ch| {
        calls.push(ch);
        None
    });
    calls.sort();
    assert_eq!(calls, ['①', '中']);
    assert_eq!(output(&tree), output(&layout(&ast, &options)));
}

#[test]
fn measured_symbols_follow_tex_scaling_and_special_text_modes() {
    for (source, scale) in [
        (r"{\scriptstyle\text{①}}", 0.7),
        (r"\verb|①|", 1.0),
        (r"\operatorname{①}", 1.0),
    ] {
        let tree = layout_with_fallback_provider(
            &parse(source).unwrap(),
            &LayoutOptions::default(),
            |ch| {
                assert_eq!(ch, '①');
                Some(measured(0.6))
            },
        );
        validate_layout(&tree).unwrap();
        glyph_x(&to_display_list(&tree).items[0], '①', "CJK-Regular");
        assert!((tree.height - 0.8 * scale).abs() < 1e-9);
        assert!((tree.depth - 0.1 * scale).abs() < 1e-9);
        assert!(
            (tree.width - 0.6 * scale).abs() < 1e-9,
            "{source}: {}",
            tree.width
        );
    }
}

#[test]
fn provider_measures_missing_fences_and_middle_once() {
    let ast = parse(r"\left【1\middle、2\right】").unwrap();
    let mut calls = Vec::new();
    let tree = layout_with_fallback_provider(&ast, &LayoutOptions::default(), |ch| {
        calls.push(ch);
        Some(measured(if ch == '、' { 0.46 } else { 1.23 }))
    });
    calls.sort();
    assert_eq!(calls, ['、', '【', '】']);
    validate_layout(&tree).unwrap();
    let items = to_display_list(&tree).items;
    let left = glyph_x(&items[0], '【', "CJK-Regular");
    let one = glyph_x(&items[1], '1', "Main-Regular");
    let middle = glyph_x(&items[2], '、', "CJK-Regular");
    let two = glyph_x(&items[3], '2', "Main-Regular");
    let right = glyph_x(&items[4], '】', "CJK-Regular");
    assert!((one - left - 1.23).abs() < 1e-9);
    assert!((two - middle - 0.46).abs() < 1e-9);
    assert!((tree.width - right - 1.23).abs() < 1e-9);
}

#[test]
fn provider_precedes_borrowed_size_metrics_but_keeps_bundled_glyphs() {
    let options = LayoutOptions::default();
    let ast = parse(r#"\char"2211 1"#).unwrap();
    let tree = layout_with_fallback_provider(&ast, &options, |ch| {
        assert_eq!(ch, '∑');
        Some(measured(0.71))
    });
    validate_layout(&tree).unwrap();
    let items = to_display_list(&tree).items;
    glyph_x(&items[0], '∑', "CJK-Regular");
    assert!((glyph_x(&items[1], '1', "Main-Regular") - 0.71).abs() < 1e-9);

    let ast = parse(r"\left(x+\alpha\middle|\sum_{i=1}^n i\right)").unwrap();
    let tree = layout_with_fallback_provider(&ast, &options, |ch| panic!("unexpected {ch}"));
    assert_eq!(output(&tree), output(&layout(&ast, &options)));
}

#[test]
fn nonpositive_link_width_preserves_measured_body_without_underline() {
    let options = LayoutOptions::default();
    let blue = options.with_color(Color::from_name("blue").unwrap());
    for (body, width) in [
        (r"g\kern{-0.8em}ⅰ", 0.22),
        (r#"g\kern{-1.25em}\char"2211"#, 0.71),
        ("①", 0.0),
    ] {
        let measure = |_| Some(measured(width));
        let plain = layout_with_fallback_provider(&parse(body).unwrap(), &blue, measure);
        assert!(plain.width <= 0.0, "{body}");

        let ast = parse(&format!(r"\href{{x}}{{{body}}}")).unwrap();
        let linked = layout_with_fallback_provider(&ast, &options, measure);
        assert_eq!(linked.width, plain.width, "{body}");
        assert_eq!(output(&linked), output(&plain), "{body}");
    }
}

#[test]
fn provider_shares_measurements_across_styles_and_modes_only_within_one_call() {
    let ast = parse(r"Ж^{Ж}{\Huge Ж}\text{Ж}\verb|Ж|\operatorname{Ж}").unwrap();
    let options = LayoutOptions::default();
    for width in [0.46, 1.23] {
        let mut calls = Vec::new();
        let tree = layout_with_fallback_provider(&ast, &options, |ch| {
            calls.push(ch);
            Some(measured(width))
        });
        assert_eq!(calls, ['Ж']);
        validate_layout(&tree).unwrap();
        let items = to_display_list(&tree).items;
        assert_eq!(items.len(), 6);
        for (item, expected_scale) in items.iter().zip([1.0, 0.7, 2.488, 1.0, 1.0, 1.0]) {
            glyph_x(item, 'Ж', "CJK-Regular");
            assert!(
                matches!(item, DisplayItem::GlyphPath { scale, .. } if (*scale - expected_scale).abs() < 1e-9)
            );
        }
        assert!((glyph_x(&items[1], 'Ж', "CJK-Regular") - width).abs() < 1e-9);
    }
}

#[test]
fn provider_caches_non_finite_measurements_as_misses() {
    let ast = parse(r"Ж1\text{Ж}").unwrap();
    let options = LayoutOptions::default();
    let expected = output(&layout(&ast, &options));
    for invalid in [
        measured(f64::NAN),
        FallbackGlyphMetrics {
            height: f64::INFINITY,
            ..measured(1.0)
        },
        FallbackGlyphMetrics {
            depth: f64::NEG_INFINITY,
            ..measured(1.0)
        },
    ] {
        let mut calls = Vec::new();
        let tree = layout_with_fallback_provider(&ast, &options, |ch| {
            calls.push(ch);
            Some(invalid)
        });
        assert_eq!(calls, ['Ж']);
        assert_eq!(output(&tree), expected);
    }
}
