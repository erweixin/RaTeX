use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ratex_parser::parse_node::ParseNode;
use ratex_parser::{parse, parse_tolerant, parse_with_options, ParseOptions, RecoveryKind};
use ratex_types::color::Color;

fn tolerant_opts() -> ParseOptions {
    ParseOptions {
        throw_on_error: false,
        error_color: "#cc0000".to_string(),
    }
}

fn assert_valid_spans(input: &str, diagnostics: &[ratex_parser::ParseDiagnostic]) {
    for d in diagnostics {
        assert!(
            d.span.start <= d.span.end && d.span.end <= input.len(),
            "span {:?} out of bounds for len {} in input {:?}",
            d.span,
            input.len(),
            input
        );
        assert!(
            input.is_char_boundary(d.span.start) && input.is_char_boundary(d.span.end),
            "span {:?} not on UTF-8 char boundaries in input {:?}",
            d.span,
            input
        );
    }
}

fn assert_valid_spans_and_colors(
    input: &str,
    nodes: &[ParseNode],
    diagnostics: &[ratex_parser::ParseDiagnostic],
) {
    assert_valid_spans(input, diagnostics);
    check_node_colors(nodes);
}

fn check_node_colors(nodes: &[ParseNode]) {
    for node in nodes {
        match node {
            ParseNode::Color { color, body, .. } => {
                assert!(
                    Color::parse(color).is_some(),
                    "unparseable color {:?} in Color node",
                    color
                );
                check_node_colors(body);
            }
            ParseNode::ColorToken { color, .. } => {
                assert!(
                    Color::parse(color).is_some(),
                    "unparseable color {:?} in ColorToken node",
                    color
                );
            }
            ParseNode::OrdGroup { body, .. }
            | ParseNode::Text { body, .. }
            | ParseNode::Styling { body, .. }
            | ParseNode::Sizing { body, .. }
            | ParseNode::LeftRight { body, .. }
            | ParseNode::Phantom { body, .. }
            | ParseNode::MClass { body, .. }
            | ParseNode::Href { body, .. }
            | ParseNode::HBox { body, .. }
            | ParseNode::Pmb { body, .. }
            | ParseNode::Html { body, .. }
            | ParseNode::OperatorName { body, .. } => check_node_colors(body),
            ParseNode::Op { body: Some(b), .. } => check_node_colors(b),
            ParseNode::SupSub { base, sup, sub, .. } => {
                if let Some(b) = base.as_deref() {
                    check_node_colors(std::slice::from_ref(b));
                }
                if let Some(s) = sup.as_deref() {
                    check_node_colors(std::slice::from_ref(s));
                }
                if let Some(s) = sub.as_deref() {
                    check_node_colors(std::slice::from_ref(s));
                }
            }
            ParseNode::GenFrac { numer, denom, .. } => {
                check_node_colors(std::slice::from_ref(numer.as_ref()));
                check_node_colors(std::slice::from_ref(denom.as_ref()));
            }
            ParseNode::Sqrt { body, index, .. } => {
                check_node_colors(std::slice::from_ref(body.as_ref()));
                if let Some(idx) = index.as_deref() {
                    check_node_colors(std::slice::from_ref(idx));
                }
            }
            ParseNode::Accent { base, .. } | ParseNode::AccentUnder { base, .. } => {
                check_node_colors(std::slice::from_ref(base.as_ref()));
            }
            ParseNode::Font { body, .. }
            | ParseNode::Overline { body, .. }
            | ParseNode::Underline { body, .. }
            | ParseNode::VPhantom { body, .. }
            | ParseNode::Smash { body, .. }
            | ParseNode::HorizBrace { base: body, .. }
            | ParseNode::Enclose { body, .. }
            | ParseNode::Lap { body, .. }
            | ParseNode::RaiseBox { body, .. }
            | ParseNode::VCenter { body, .. } => {
                check_node_colors(std::slice::from_ref(body.as_ref()));
            }
            ParseNode::Array { body, .. } => {
                for row in body {
                    check_node_colors(row);
                }
            }
            _ => {}
        }
    }
}

/// `true` when recovery gave up and returned the entire input as one red literal.
fn is_whole_input_literal(nodes: &[ParseNode], input: &str) -> bool {
    // A lone unknown command (`\\fr`) legitimately becomes one red literal; only multi-token input counts.
    if !input.trim().contains([' ', '{', '}', '&', '^', '_']) {
        return false;
    }
    let [ParseNode::Color { body, .. }] = nodes else {
        return false;
    };
    let [ParseNode::Text { body, .. }] = body.as_slice() else {
        return false;
    };
    body.iter()
        .filter_map(|n| n.symbol_text())
        .collect::<String>()
        == input.trim()
}

#[test]
fn strict_mode_still_errors() {
    for bad in [
        r"\unknowncmd",
        r"{x",
        r"x^2^3",
        r"\frac{a}",
        r"\left( x",
        r"\right)",
        r"\begin{matrix} a",
        r"a \over b \over c",
    ] {
        assert!(parse(bad).is_err(), "strict mode should reject {bad:?}");
        assert!(
            parse_with_options(bad, &ParseOptions::default()).is_err(),
            "default options should reject {bad:?}"
        );
    }
}

#[test]
fn katex_unsupported_cmd_ast_parity() {
    let out = parse_tolerant(r"\foo", &tolerant_opts()).unwrap();
    assert_valid_spans_and_colors(r"\foo", &out.nodes, &out.diagnostics);
    assert_eq!(out.diagnostics.len(), 1);
    assert_eq!(out.diagnostics[0].kind, RecoveryKind::UnknownCommand);
    assert_eq!(out.diagnostics[0].span, 0..4);
    assert_eq!(out.nodes.len(), 1);
    match &out.nodes[0] {
        ParseNode::Color { color, body, .. } => {
            assert_eq!(color, "#cc0000");
            assert_eq!(body.len(), 1);
            match &body[0] {
                ParseNode::Text {
                    body: text_body, ..
                } => {
                    let chars: String = text_body.iter().filter_map(|n| n.symbol_text()).collect();
                    assert_eq!(chars, r"\foo");
                }
                other => panic!("expected Text node inside Color, got {other:?}"),
            }
        }
        other => panic!("expected Color node, got {other:?}"),
    }
}

#[test]
fn error_color_sanitization() {
    for (raw, expected) in [
        ("#00ff00", "#00ff00"),
        ("blue", "blue"),
        ("112233", "#112233"),
        ("", "#cc0000"),
        ("   ", "#cc0000"),
        ("not-a-color", "#cc0000"),
    ] {
        let opts = ParseOptions {
            throw_on_error: false,
            error_color: raw.to_string(),
        };
        let out = parse_tolerant(r"\foo", &opts).unwrap();
        match &out.nodes[0] {
            ParseNode::Color { color, .. } => assert_eq!(color, expected),
            other => panic!("expected Color for {raw:?}, got {other:?}"),
        }
    }
}

#[test]
fn recovery_matrix_all_categories() {
    let cases: &[(&str, RecoveryKind)] = &[
        (r"\unknown + x", RecoveryKind::UnknownCommand),
        (r"x + \", RecoveryKind::UnknownCommand),
        (
            r"\begin{unknownenv} x \end{unknownenv}",
            RecoveryKind::UnknownCommand,
        ),
        (r"\text{\frac{1}{2}}", RecoveryKind::ModeIncompatible),
        (r"\text{a_b}", RecoveryKind::ModeIncompatible),
        (r"\text{x^2 and \sout{y_1}}", RecoveryKind::ModeIncompatible),
        (r"a $ b", RecoveryKind::ModeIncompatible),
        (r"\)", RecoveryKind::ModeIncompatible),
        (r"\ss", RecoveryKind::ModeIncompatible),
        (r"{x + 1", RecoveryKind::UnclosedBrace),
        (r"{", RecoveryKind::UnclosedBrace),
        (r"\begingroup x", RecoveryKind::UnclosedBrace),
        (r"\frac{a+b", RecoveryKind::UnclosedBrace),
        (r"\text{$x}", RecoveryKind::UnclosedBrace),
        (r"\text{\(x}", RecoveryKind::UnclosedBrace),
        (r"a } b", RecoveryKind::UnmatchedCloseBrace),
        (r"a \endgroup b", RecoveryKind::UnmatchedCloseBrace),
        (r"\frac{a}", RecoveryKind::MissingArgument),
        (r"\frac}", RecoveryKind::MissingArgument),
        (r"\sqrt", RecoveryKind::MissingArgument),
        (r"\sqrt[3", RecoveryKind::MissingArgument),
        (r"{\sqrt[3}", RecoveryKind::MissingArgument),
        (r"\color{#12} x", RecoveryKind::MissingArgument),
        (r"\color{} x", RecoveryKind::MissingArgument),
        (r"\kern{10zz}", RecoveryKind::MissingArgument),
        (r"\kern", RecoveryKind::MissingArgument),
        (r"\rule{1em}", RecoveryKind::MissingArgument),
        (r"\verb|abc", RecoveryKind::MissingArgument),
        (r"\verb", RecoveryKind::MissingArgument),
        (r"\char", RecoveryKind::MissingArgument),
        (r"\char99999999999999999999", RecoveryKind::MissingArgument),
        (r"\char{abc}", RecoveryKind::MissingArgument),
        (r"\sum^\inf", RecoveryKind::MissingArgument),
        (r"\def\foo", RecoveryKind::MissingArgument),
        (r"\def\foo#a{1}", RecoveryKind::MissingArgument),
        (r"\let", RecoveryKind::MissingArgument),
        (r"\futurelet", RecoveryKind::MissingArgument),
        (r"\newcommand{\f}[1", RecoveryKind::MissingArgument),
        (r"x^", RecoveryKind::InvalidScript),
        (r"x_", RecoveryKind::InvalidScript),
        (r"{x^}", RecoveryKind::InvalidScript),
        (r"x^2^3", RecoveryKind::InvalidScript),
        (r"x_1_2", RecoveryKind::InvalidScript),
        (r"x^2'", RecoveryKind::InvalidScript),
        (r"x²^3", RecoveryKind::InvalidScript),
        (r"x₁_2", RecoveryKind::InvalidScript),
        (r"\left( x", RecoveryKind::UnclosedLeftDelim),
        (r"{\left( x}", RecoveryKind::UnclosedLeftDelim),
        (
            r"\begin{matrix} \left( x & y \end{matrix}",
            RecoveryKind::UnclosedLeftDelim,
        ),
        (
            r"\begin{matrix} \left( x \\ y \end{matrix}",
            RecoveryKind::UnclosedLeftDelim,
        ),
        (r"\right) + x", RecoveryKind::UnmatchedRightDelim),
        (r"\middle|", RecoveryKind::UnmatchedRightDelim),
        (r"\begin{matrix} a & b", RecoveryKind::UnclosedEnvironment),
        (r"{\begin{matrix} a & b}", RecoveryKind::UnclosedEnvironment),
        (r"\begin", RecoveryKind::UnclosedEnvironment),
        (r"\end{matrix} + x", RecoveryKind::UnclosedEnvironment),
        (r"\hline", RecoveryKind::TableStructure),
        (
            r"\begin{array}{c} a & b \end{array}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{subarray}{cc} a & b \end{subarray}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{alignat}{1} a & b & c & d \end{alignat}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{array}{xyz} a \end{array}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{matrix*}[z] a \end{matrix*}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{pmatrix} a \end{matrix}",
            RecoveryKind::TableStructure,
        ),
        (r"\begin{CD} A @ \end{CD}", RecoveryKind::TableStructure),
        (r"\begin{CD} A @? B \end{CD}", RecoveryKind::TableStructure),
        (
            r"\begin{prooftree}\end{prooftree}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{prooftree}\UnaryInfC{A}\end{prooftree}",
            RecoveryKind::TableStructure,
        ),
        (
            r"\begin{prooftree}\AxiomC{A}\AxiomC{B}\end{prooftree}",
            RecoveryKind::TableStructure,
        ),
        (r"a \over b \over c", RecoveryKind::MisplacedModifier),
        (r"a \over b \choose c", RecoveryKind::MisplacedModifier),
        (r"2^\def\foo{1}2", RecoveryKind::MisplacedModifier),
        (r"\global x", RecoveryKind::MisplacedModifier),
        (r"\newcommand{\frac}{x}", RecoveryKind::MisplacedModifier),
        (
            r"\begin{align} a \tag{1} \tag{2} \end{align}",
            RecoveryKind::MisplacedModifier,
        ),
        (
            r"\begin{align} a \tag{1} b \end{align}",
            RecoveryKind::MisplacedModifier,
        ),
        (
            r"\begin{align} a \tag{1} \nonumber \end{align}",
            RecoveryKind::MisplacedModifier,
        ),
        (
            r"\begin{prooftree}\AxiomC{A}\LeftLabel{L}\end{prooftree}",
            RecoveryKind::MisplacedModifier,
        ),
        (
            r"\begin{prooftree}\AxiomC{A} \bogus \end{prooftree}",
            RecoveryKind::MisplacedModifier,
        ),
        ("a \u{0007} b", RecoveryKind::FallbackLiteral),
        ("{a \u{0007} b}", RecoveryKind::FallbackLiteral),
    ];

    for &(input, expected_kind) in cases {
        let out = parse_tolerant(input, &tolerant_opts())
            .unwrap_or_else(|e| panic!("expected recovery on {input:?}, got err: {e}"));
        assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
        assert!(
            out.diagnostics.iter().any(|d| d.kind == expected_kind),
            "input {input:?}: expected diagnostic kind {:?}, got {:?}",
            expected_kind,
            out.diagnostics
        );
    }
}

/// Whatever strict mode accepts must come back from tolerant mode with the same AST and no
/// diagnostics: recovery is only allowed where strict mode would have failed.
#[test]
fn strictly_valid_input_has_no_diagnostics_and_same_ast() {
    for ok in [
        r"3\nolimits_2^2",
        r"'",
        r"\rq",
        r"''^2",
        r"^2",
        r"_1",
        "²",
        "₁",
        r"x\limits",
        r"\limits_1^2",
        r"x \limits_1^2",
        r"\sum\nolimits_a^b",
        r"\begin{cases} x & y & z \end{cases}",
        r"\frac{a}{b}",
    ] {
        let strict = parse(ok).unwrap_or_else(|e| panic!("strict rejected {ok:?}: {e}"));
        let out = parse_tolerant(ok, &tolerant_opts()).unwrap();
        assert!(out.diagnostics.is_empty(), "{ok:?}: {:?}", out.diagnostics);
        assert_eq!(
            serde_json::to_string(&strict).unwrap(),
            serde_json::to_string(&out.nodes).unwrap(),
            "AST differs for {ok:?}"
        );
    }
}

/// An unclosed `{` in one cell must not swallow the following cells, rows and `\end{...}`: the
/// damage stays in its own row and the environment still comes back as a table.
#[test]
fn unclosed_brace_stays_inside_its_table_row() {
    for (input, rows) in [
        (r"\begin{aligned} x &= \frac{a \\ y &= 2 \end{aligned}", 2),
        (
            r"\begin{aligned} x &= 1 \\ y &= \sqrt{2 \\ z &= 3 \end{aligned}",
            3,
        ),
        (r"\begin{aligned} y &= {2 \\ z &= 3 \end{aligned}", 2),
        (r"\begin{matrix} x^2 & {a \\ b & c \end{matrix}", 2),
        (
            r"\begin{aligned} x &= \frac{a{b \\ y &= 2 \\ z &= 3 \end{aligned}",
            3,
        ),
        (
            r"\begin{aligned} \frac{a}{b} &= 1 \\ c &= \frac{d \end{aligned}",
            2,
        ),
        (r"\begin{aligned} x &= \frac{a \\ y &= 2", 2),
        (
            r"\begin{matrix} \frac{a & \frac{b}{c} \\ d & e \end{matrix}",
            2,
        ),
        (
            r"\begin{aligned} x &= \frac{\begin{matrix} a & b \end{matrix}}{c \\ y &= 2 \end{aligned}",
            2,
        ),
    ] {
        let out = parse_tolerant(input, &tolerant_opts()).unwrap();
        assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
        assert!(
            out.diagnostics
                .iter()
                .any(|d| d.kind == RecoveryKind::UnclosedBrace),
            "{input:?}: {:?}",
            out.diagnostics
        );
        match out.nodes.as_slice() {
            [ParseNode::Array { body, .. }] => assert_eq!(body.len(), rows, "{input:?}"),
            other => panic!("{input:?} degraded to {other:?}"),
        }
    }
}

#[test]
fn trailing_tab_in_last_row_keeps_the_row() {
    fn array_rows(nodes: &[ParseNode]) -> usize {
        match nodes {
            [ParseNode::Array { body, .. }] => body.len(),
            [ParseNode::LeftRight { body, .. }] => array_rows(body),
            other => panic!("expected Array or LeftRight(Array), got {other:?}"),
        }
    }

    // Strict mode: a trailing `&` before `\end` has two cells on the second row and must keep it,
    // while a trailing `\\` before `\end` still drops the empty row.
    assert_eq!(
        array_rows(&parse(r"\begin{pmatrix} 1 & 2 \\ 3 & \end{pmatrix}").unwrap()),
        2
    );
    assert_eq!(
        array_rows(&parse(r"\begin{pmatrix} 1 & 2 \\ \end{pmatrix}").unwrap()),
        1
    );

    // Tolerant mode: live-typing an incomplete row after `&` keeps the row already typed.
    for (input, rows) in [
        (r"\begin{pmatrix} 1 & 2 \\ 3 &", 2),
        (r"\begin{aligned} x &= 1 \\ y &=", 2),
        (r"\begin{pmatrix} 1 & 2 \\", 1),
    ] {
        let out = parse_tolerant(input, &tolerant_opts()).unwrap();
        assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
        assert_eq!(array_rows(&out.nodes), rows, "{input:?}");
    }
}

#[test]
fn one_problem_yields_one_diagnostic() {
    for input in [r"\char", r"\char`", r"\sqrt", r"x^"] {
        let out = parse_tolerant(input, &tolerant_opts()).unwrap();
        assert_eq!(out.diagnostics.len(), 1, "{input:?}: {:?}", out.diagnostics);
    }
}

#[test]
fn stray_limits_before_text_still_recovers() {
    let out = parse_tolerant(r"\limits x", &tolerant_opts()).unwrap();
    assert!(!out.diagnostics.is_empty());
    assert_valid_spans_and_colors(r"\limits x", &out.nodes, &out.diagnostics);
}

#[cfg(feature = "mhchem")]
#[test]
fn mhchem_syntax_error_recovers() {
    let out = parse_tolerant(r"\ce{H2O}}", &tolerant_opts()).unwrap();
    assert_valid_spans_and_colors(r"\ce{H2O}}", &out.nodes, &out.diagnostics);
    assert!(!out.diagnostics.is_empty());
}

#[test]
fn utf8_and_outer_dollar_spans_are_valid() {
    let input = "  $$ \\text{中文} + \\unknown + 😀 $$  ";
    let out = parse_tolerant(input, &tolerant_opts()).unwrap();
    assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
    let diag = out
        .diagnostics
        .iter()
        .find(|d| d.kind == RecoveryKind::UnknownCommand)
        .expect("missing UnknownCommand diagnostic");
    assert_eq!(&input[diag.span.clone()], r"\unknown");
}

#[test]
fn hard_resource_limits_never_recover() {
    let opts = tolerant_opts();

    // 1. Recursion limit exceeded (> 32)
    let deep_braces = format!("{}x{}", "{".repeat(33), "}".repeat(33));
    let err = parse_tolerant(&deep_braces, &opts).unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");

    let deep_unclosed = "{".repeat(33);
    let err = parse_tolerant(&deep_unclosed, &opts).unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");

    // 2. Too many expansions
    let err = parse_tolerant(r"\def\a{\a}\a", &opts).unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");

    // 3. Macro expansion resource limit exceeded
    let err = parse_tolerant(
        r"\def\d#1{#1#1}\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{\d{x}}}}}}}}}}}}}}}}}",
        &opts,
    )
    .unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");

    // 4. Layout resource limit exceeded
    let pmb16 = format!(r"{}x{}", r"\pmb{".repeat(16), "}".repeat(16));
    let err = parse_tolerant(&pmb16, &opts).unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");
}

#[test]
fn depth_31_and_32_boundary_errors_recover_without_exceeding_depth_limit() {
    let opts = tolerant_opts();
    for depth in [30usize, 31] {
        for inner in [
            r"\unknown",
            r"x^",
            r"x^\unknown",
            r"a \over b \over c",
            r"\tag",
            r"\sqrt",
            r"{",
        ] {
            let input = format!("{}{}{}", "{".repeat(depth), inner, "}".repeat(depth));
            let out = parse_tolerant(&input, &opts)
                .unwrap_or_else(|e| panic!("depth {depth} with {inner:?} failed: {e}"));
            assert_valid_spans_and_colors(&input, &out.nodes, &out.diagnostics);
            assert!(!out.diagnostics.is_empty());
        }
    }

    // Enclosing structures that add two wrapper levels (`Array -> OrdGroup`, `\text{$}`) must
    // recover cleanly up to their maximum legal strict depth without synthetic `Color`/`Text`
    // nodes tripping `MAX_INPUT_DEPTH`.
    for (depth, inner) in [
        (29usize, r"\begin{CD} A @ \end{CD}"),
        (29usize, r"\begin{array}{c} a & b \end{array}"),
        (30usize, r"\text{$}"),
    ] {
        let input = format!("{}{}{}", "{".repeat(depth), inner, "}".repeat(depth));
        let out = parse_tolerant(&input, &opts)
            .unwrap_or_else(|e| panic!("depth {depth} with {inner:?} failed: {e}"));
        assert_valid_spans_and_colors(&input, &out.nodes, &out.diagnostics);
        assert!(!out.diagnostics.is_empty());
    }

    // Genuine over-limit nesting (`32` braces + `SupSub` = depth 33) must still fail.
    let over = format!("{}x^\\unknown{}", "{".repeat(32), "}".repeat(32));
    let err = parse_tolerant(&over, &opts).unwrap_err();
    assert!(err.is_hard_resource_limit(), "unexpected err: {err}");
}

#[test]
fn cd_subparse_unclosed_brace_does_not_swallow_outer_end() {
    let opts = tolerant_opts();
    for input in [
        r"\begin{CD} {a \end{CD} + x",
        r"\begin{CD} A @>{\alpha>{}>> B \\ C @= D \end{CD} + y",
    ] {
        let out = parse_tolerant(input, &opts).unwrap();
        assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
        assert!(
            out.diagnostics
                .iter()
                .all(|d| d.kind != RecoveryKind::UnclosedEnvironment),
            "subparse swallowed outer \\end{{CD}} in {input:?}: {:?}",
            out.diagnostics
        );
        assert!(
            matches!(out.nodes.first(), Some(ParseNode::Array { .. })),
            "expected leading CD Array node in {input:?}, got {:?}",
            out.nodes
        );
        assert!(
            out.nodes.len() >= 3,
            "expected trailing `+ x` outside CD in {input:?}, got {:?}",
            out.nodes
        );
    }
}

#[test]
fn starred_matrix_invalid_alignment_does_not_leak_closing_bracket() {
    let opts = tolerant_opts();
    for input in [
        r"\begin{pmatrix*}[x] 1 & 2 \end{pmatrix*}",
        r"\begin{pmatrix*}[] 1 & 2 \end{pmatrix*}",
    ] {
        let out = parse_tolerant(input, &opts).unwrap();
        assert_valid_spans_and_colors(input, &out.nodes, &out.diagnostics);
        let json = serde_json::to_string(&out.nodes).unwrap();
        assert!(
            !json.contains(r#""text":"]""#),
            "closing `]` leaked into matrix cell for {input:?}: {json}"
        );
    }

    // Strict-mode invariance on empty `\newcommand{}{...}`.
    assert!(parse(r"\newcommand{}{a}\newcommand{}{b}").is_err());
    assert!(parse(r"\newcommand{}{a}\renewcommand{}{b}").is_ok());
}

#[test]
fn golden_prefix_sweep_parses_100_percent_without_panics() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let golden_dir = root.join("tests/golden");
    let files = [
        "test_cases.txt",
        "test_cases_prooftree.txt",
        "test_cases_slashed.txt",
        "test_cases_centernot.txt",
    ];

    let opts = tolerant_opts();
    let mut total_cases = 0usize;
    let mut total_prefixes = 0usize;
    let mut whole_input_fallbacks: Vec<String> = Vec::new();

    for name in files {
        let path = golden_dir.join(name);
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !cfg!(feature = "mhchem") && (line.contains(r"\ce") || line.contains(r"\pu")) {
                continue;
            }
            total_cases += 1;
            for (byte_idx, ch) in line.char_indices() {
                let end = byte_idx + ch.len_utf8();
                let prefix = &line[..end];
                total_prefixes += 1;
                let out = parse_tolerant(prefix, &opts).unwrap_or_else(|e| {
                    panic!("prefix sweep failed on {name} prefix {prefix:?}: {e}")
                });
                assert_valid_spans(prefix, &out.diagnostics);
                if is_whole_input_literal(&out.nodes, prefix) {
                    whole_input_fallbacks.push(format!("{name}: {prefix:?}"));
                }
            }
        }
    }

    println!(
        "golden prefix sweep: {total_cases} cases, {total_prefixes} prefixes, 100% parsed cleanly"
    );
    assert!(
        total_cases > 1000,
        "expected >1000 golden cases, got {total_cases}"
    );
    assert!(total_prefixes > 10_000);
    println!(
        "whole-input fallbacks: {} of {total_prefixes}; first: {:?}",
        whole_input_fallbacks.len(),
        &whole_input_fallbacks[..whole_input_fallbacks.len().min(25)]
    );
}

/// Every golden case that strict mode parses must round-trip through tolerant mode unchanged
/// (same AST, no diagnostics); recovery may only kick in where strict mode would fail.
#[test]
fn golden_cases_valid_in_strict_mode_are_untouched_by_tolerant_mode() {
    let golden_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden");
    let opts = tolerant_opts();
    let mut checked = 0usize;
    let mut diverged: Vec<String> = Vec::new();
    for name in [
        "test_cases.txt",
        "test_cases_prooftree.txt",
        "test_cases_slashed.txt",
        "test_cases_centernot.txt",
    ] {
        let content = std::fs::read_to_string(golden_dir.join(name)).unwrap();
        for line in content.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !cfg!(feature = "mhchem") && (line.contains(r"\ce") || line.contains(r"\pu")) {
                continue;
            }
            let Ok(strict) = parse(line) else { continue };
            checked += 1;
            let out = parse_tolerant(line, &opts).unwrap();
            let same_ast = serde_json::to_string(&strict).unwrap()
                == serde_json::to_string(&out.nodes).unwrap();
            if !out.diagnostics.is_empty() || !same_ast {
                diverged.push(format!("{line:?}: {:?}", out.diagnostics));
            }
        }
    }
    assert!(checked > 1000, "only {checked} golden cases checked");
    assert!(
        diverged.is_empty(),
        "{} divergences: {diverged:#?}",
        diverged.len()
    );
}

/// Deleting any single `}` from a golden table formula leaves a brace unclosed in the middle of
/// the input. Recovery must keep the damage local rather than turn the whole input into one red
/// literal.
#[test]
fn deleting_a_closing_brace_never_degrades_the_whole_input() {
    let golden_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden");
    let opts = tolerant_opts();
    let (mut mutations, mut degraded) = (0usize, Vec::new());
    for name in ["test_cases.txt", "test_cases_prooftree.txt"] {
        let content = std::fs::read_to_string(golden_dir.join(name)).unwrap();
        for line in content.lines().map(str::trim) {
            if line.is_empty()
                || line.starts_with('#')
                || !line.contains(r"\begin{")
                || line.contains(r"\ce")
            {
                continue;
            }
            for (at, _) in line.match_indices('}') {
                let mut mutated = String::from(&line[..at]);
                mutated.push_str(&line[at + 1..]);
                mutations += 1;
                let Ok(out) = parse_tolerant(&mutated, &opts) else {
                    continue;
                };
                if is_whole_input_literal(&out.nodes, &mutated) {
                    degraded.push(mutated);
                }
            }
        }
    }
    println!(
        "brace deletions: {mutations}, whole-input fallbacks: {}",
        degraded.len()
    );
    assert!(mutations > 300, "only {mutations} mutations");
    assert!(
        degraded.is_empty(),
        "{} of {mutations} degraded, first: {:#?}",
        degraded.len(),
        &degraded[..degraded.len().min(15)]
    );
}

#[test]
fn cli_parse_flags() {
    let bin = env!("CARGO_BIN_EXE_parse");

    // Default strict mode fails on invalid input
    let mut strict = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn parse binary");
    strict
        .stdin
        .take()
        .unwrap()
        .write_all(b"\\unknown\n")
        .unwrap();
    let strict_out = strict.wait_with_output().unwrap();
    assert!(strict_out.status.success());
    let strict_str = String::from_utf8(strict_out.stdout).unwrap();
    assert!(strict_str.contains(r#""error":true"#), "got: {strict_str}");

    // Tolerant mode with custom error color succeeds
    let mut tolerant = Command::new(bin)
        .args(["--no-throw-on-error", "--error-color=#00aa00"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn parse binary");
    tolerant
        .stdin
        .take()
        .unwrap()
        .write_all(b"\\unknown\n")
        .unwrap();
    let tol_out = tolerant.wait_with_output().unwrap();
    assert!(tol_out.status.success());
    let tol_str = String::from_utf8(tol_out.stdout).unwrap();
    assert!(!tol_str.contains(r#""error":true"#), "got: {tol_str}");
    assert!(tol_str.contains("#00aa00"), "got: {tol_str}");
}
