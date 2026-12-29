use ratex_layout::{layout, to_display_list, validate_layout, LayoutOptions};
use ratex_parser::parser::parse;
use ratex_types::display_item::DisplayItem;

struct Glyph {
    ch: char,
    font: String,
    scale: f64,
    x: f64,
}

fn glyphs(source: &str) -> Vec<Glyph> {
    let tree = layout(&parse(source).unwrap(), &LayoutOptions::default());
    validate_layout(&tree).unwrap();
    to_display_list(&tree)
        .items
        .into_iter()
        .filter_map(|item| match item {
            DisplayItem::GlyphPath {
                char_code,
                font,
                scale,
                x,
                ..
            } => Some(Glyph {
                ch: char::from_u32(char_code).unwrap(),
                font,
                scale,
                x,
            }),
            _ => None,
        })
        .collect()
}

#[test]
fn mbox_keeps_full_size_in_math_and_inherits_the_current_text_size() {
    for (source, expected) in [
        (r"x_{\mbox{ABC}}", 1.0),
        (r"x^{\mbox{ABC}}", 1.0),
        (r"x_{\text{A\mbox{B}C}}", 0.7),
        (r"x_{y_{\text{A\mbox{B}C}}}", 0.5),
    ] {
        let output = glyphs(source);
        let mut letters = output.iter().filter(|g| g.ch.is_ascii_uppercase());
        assert_eq!(letters.clone().map(|g| g.ch).collect::<String>(), "ABC");
        assert!(
            letters.all(|g| (g.scale - expected).abs() < 1e-10),
            "{source}"
        );
    }
}

#[test]
fn boxes_reset_math_fonts_and_inherit_text_fonts() {
    // Use capitals covered by AMS so missing-glyph fallback cannot mask font leakage.
    for (source, outer, inner) in [
        (r"\mathbb{A\mbox{B}C}", "AMS-Regular", "Main-Regular"),
        (r"\mathbb{A\hbox{B}C}", "AMS-Regular", "Main-Regular"),
        (r"\textbf{A\mbox{B}C}", "Main-Bold", "Main-Bold"),
        (r"\textbf{A\hbox{B}C}", "Main-Bold", "Main-Bold"),
        (r"\textit{A\mbox{B}C}", "Main-Italic", "Main-Italic"),
        (
            r"\textsf{A\mbox{\mbox{B}}C}",
            "SansSerif-Regular",
            "SansSerif-Regular",
        ),
        (
            r"\texttt{A\mbox{B}C}",
            "Typewriter-Regular",
            "Typewriter-Regular",
        ),
    ] {
        let output = glyphs(source);
        let fonts: Vec<_> = output.iter().map(|g| g.font.as_str()).collect();
        assert_eq!(fonts, [outer, inner, outer], "{source}");
    }
}

#[test]
fn inherited_fonts_preserve_mathematical_alphabets() {
    // The bundled fonts store these glyphs at ASCII slots in specific faces.
    for source in [
        r"\textbf{L\mbox{𝔸𝑥𝒜𝟷}R}",
        r"\textbf{L\hbox{𝔸𝑥𝒜𝟷}R}",
        r"\mathbf{L𝔸𝑥𝒜𝟷R}",
    ] {
        let output = glyphs(source);
        let letters: Vec<_> = output.iter().map(|g| (g.ch, g.font.as_str())).collect();
        assert_eq!(
            letters,
            [
                ('L', "Main-Bold"),
                ('𝔸', "AMS-Regular"),
                ('𝑥', "Math-Italic"),
                ('𝒜', "Script-Regular"),
                ('𝟷', "Typewriter-Regular"),
                ('R', "Main-Bold"),
            ],
            "{source}"
        );
    }
}

#[test]
fn styled_boxes_keep_double_struck_letters_in_the_ams_font() {
    // The symbol table maps these seven letters to ASCII slots in AMS.
    for (source, expected) in [
        (r"\textmd{\mbox{ℂℍℕℙℚℝℤ}}", "CHNPQRZ"),
        (r"\textup{\hbox{ℂℍℕℙℚℝℤ}}", "CHNPQRZ"),
        (r"\textbf{\mbox{𝔸𝔹ℂ𝔻𝔼}}", "𝔸𝔹C𝔻𝔼"),
    ] {
        let output = glyphs(source);
        let letters: Vec<_> = output.iter().map(|g| (g.ch, g.font.as_str())).collect();
        let expected: Vec<_> = expected.chars().map(|ch| (ch, "AMS-Regular")).collect();
        assert_eq!(letters, expected, "{source}");
    }

    let output = glyphs(r"\textbf{\mbox{Rℝ}}");
    let letters: Vec<_> = output.iter().map(|g| (g.ch, g.font.as_str())).collect();
    assert_eq!(letters, [('R', "Main-Bold"), ('R', "AMS-Regular")]);
}

#[test]
fn mbox_respects_local_font_changes_and_inline_math() {
    let output = glyphs(r"\textbf{\mbox{A\textmd{B}$v$C}}");
    let letters: Vec<_> = output.iter().map(|g| (g.ch, g.font.as_str())).collect();
    assert_eq!(
        letters,
        [
            ('A', "Main-Bold"),
            ('B', "Main-Regular"),
            ('v', "Math-Italic"),
            ('C', "Main-Bold"),
        ]
    );
}

#[test]
fn mbox_renders_text_and_preserves_trailing_space_in_cases() {
    let source = r"\begin{cases} 1 & \mbox{if } x \ge 0 \\ 0 & \mbox{otherwise} \end{cases}";
    let spaced = glyphs(source);
    let words: String = spaced
        .iter()
        .filter(|g| g.font == "Main-Regular" && g.ch.is_ascii_alphabetic())
        .map(|g| g.ch)
        .collect();
    assert_eq!(words, "ifotherwise");

    let unspaced = glyphs(&source.replace("if ", "if"));
    let x_pos = |row: &[Glyph]| row.iter().find(|g| g.ch == 'x').unwrap().x;
    assert!((x_pos(&spaced) - x_pos(&unspaced) - 0.25).abs() < 1e-10);
}
