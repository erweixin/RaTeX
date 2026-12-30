use ratex_layout::{layout, LayoutOptions};
use ratex_parser::parser::parse;

fn width(source: &str) -> f64 {
    layout(&parse(source).unwrap(), &LayoutOptions::default()).width
}

#[test]
fn fraction_is_spaced_like_an_ordinary_atom() {
    // Braces make an ordinary atom, so they must not change the spacing.
    for (bare, braced) in [
        (r"2\frac{1}{3}", r"2{\frac{1}{3}}"),
        (r"x\frac{1}{2}y", r"x{\frac{1}{2}}y"),
        (r"-\frac{1}{2}", r"-{\frac{1}{2}}"),
        (r"\frac{1}{2}(x+1)", r"{\frac{1}{2}}(x+1)"),
        (r"\frac{1}{2}, \frac{3}{4}", r"{\frac{1}{2}}, {\frac{3}{4}}"),
    ] {
        let (got, want) = (width(bare), width(braced));
        assert!((got - want).abs() < 1e-9, "{bare}: {got} != {want}");
    }
}
