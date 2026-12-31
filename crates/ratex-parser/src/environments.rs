use std::collections::HashMap;

use ratex_lexer::token::{SourceLocation, Token};

use crate::error::{ParseError, ParseResult, RecoveryKind};
use crate::macro_expander::MacroDefinition;
use crate::parse_node::{
    AlignSpec, AlignType, ArrayTag, Measurement, Mode, ParseNode, ProofBranch, ProofLineStyle,
    StyleStr,
};
use crate::parser::Parser;
use crate::recovery::{ends_array_body_tolerant, ends_matrix_align_opt, ends_prooftree_tolerant};
use crate::stack_safety::parse_nodes_logical_depth;

// ── Environment registry ─────────────────────────────────────────────────

pub struct EnvContext<'a, 'b> {
    pub mode: Mode,
    pub env_name: String,
    pub parser: &'a mut Parser<'b>,
}

pub type EnvHandler = fn(
    ctx: &mut EnvContext,
    args: Vec<ParseNode>,
    opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode>;

pub struct EnvSpec {
    pub num_args: usize,
    pub num_optional_args: usize,
    pub handler: EnvHandler,
}

pub static ENVIRONMENTS: std::sync::LazyLock<HashMap<&'static str, EnvSpec>> =
    std::sync::LazyLock::new(|| {
        let mut map = HashMap::new();
        register_array(&mut map);
        register_matrix(&mut map);
        register_cases(&mut map);
        register_align(&mut map);
        register_gathered(&mut map);
        register_equation(&mut map);
        register_smallmatrix(&mut map);
        register_alignat(&mut map);
        register_subarray(&mut map);
        register_cd(&mut map);
        register_prooftree(&mut map);
        map
    });

// ── ArrayConfig ──────────────────────────────────────────────────────────

#[derive(Default)]
pub struct ArrayConfig {
    pub hskip_before_and_after: Option<bool>,
    pub add_jot: Option<bool>,
    pub cols: Option<Vec<AlignSpec>>,
    pub arraystretch: Option<f64>,
    pub col_separation_type: Option<String>,
    pub single_row: bool,
    pub empty_single_row: bool,
    pub max_num_cols: Option<usize>,
    pub leqno: Option<bool>,
    pub auto_number: bool,
}

// ── parseArray ───────────────────────────────────────────────────────────

/// Pull a trailing `\\tag{…}` or `\\nonumber`/`\\notag` off the last cell of a row.
/// Returns `Auto(true)` when the row is eligible for auto-numbering.
/// The `auto_number` parameter controls the default when no marker is found.
fn extract_trailing_tag_from_last_cell(
    parser: &mut Parser,
    row: &mut [ParseNode],
    auto_number: bool,
) -> ParseResult<ArrayTag> {
    let default_tag = if auto_number {
        ArrayTag::Auto(true)
    } else {
        ArrayTag::Auto(false)
    };
    let Some(last) = row.last_mut() else {
        return Ok(default_tag);
    };

    let inner: &mut ParseNode = match last {
        ParseNode::Styling { body, .. } => {
            if body.len() != 1 {
                return Ok(default_tag);
            }
            &mut body[0]
        }
        _ => last,
    };

    let obody = match inner {
        ParseNode::OrdGroup { body, .. } => body,
        _ => return Ok(default_tag),
    };

    // Look for \\tag
    let tag_indices: Vec<usize> = obody
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(n, ParseNode::Tag { .. }))
        .map(|(i, _)| i)
        .collect();

    // Look for \\nonumber / \\notag
    let nonumber_indices: Vec<usize> = obody
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(n, ParseNode::NoNumber { .. }))
        .map(|(i, _)| i)
        .collect();

    let validation_err = if !tag_indices.is_empty() && !nonumber_indices.is_empty() {
        Some("Cannot use both \\tag and \\nonumber in the same row")
    } else if tag_indices.len() > 1 {
        Some("Multiple \\tag in a row")
    } else if tag_indices.len() == 1 && tag_indices[0] != obody.len() - 1 {
        Some("\\tag must appear at the end of the row after the equation body")
    } else if nonumber_indices.len() > 1 {
        Some("Multiple \\nonumber in a row")
    } else if nonumber_indices.len() == 1 && nonumber_indices[0] != obody.len() - 1 {
        Some("\\nonumber must appear at the end of the row")
    } else {
        None
    };

    if let Some(msg) = validation_err {
        parser.tolerate(RecoveryKind::MisplacedModifier, ParseError::msg(msg), None)?;
    }

    let result = if matches!(obody.last(), Some(ParseNode::Tag { .. })) {
        match obody.pop() {
            Some(ParseNode::Tag { tag, .. }) if !tag.is_empty() => ArrayTag::Explicit(tag),
            _ => ArrayTag::Auto(false),
        }
    } else if matches!(obody.last(), Some(ParseNode::NoNumber { .. })) {
        obody.pop();
        ArrayTag::Auto(false)
    } else {
        default_tag
    };

    if validation_err.is_some() {
        for node in obody.iter_mut() {
            if matches!(node, ParseNode::Tag { .. }) {
                *node = parser.error_literal("\\tag", None);
            } else if matches!(node, ParseNode::NoNumber { .. }) {
                *node = parser.error_literal("\\nonumber", None);
            }
        }
    }

    Ok(result)
}

fn get_hlines(parser: &mut Parser) -> ParseResult<Vec<bool>> {
    let mut hline_info = Vec::new();
    parser.consume_spaces()?;

    let mut nxt = parser.fetch()?.text.clone();
    if nxt == "\\relax" {
        parser.consume();
        parser.consume_spaces()?;
        nxt = parser.fetch()?.text.clone();
    }
    while nxt == "\\hline" || nxt == "\\hdashline" {
        parser.consume();
        hline_info.push(nxt == "\\hdashline");
        parser.consume_spaces()?;
        nxt = parser.fetch()?.text.clone();
    }
    Ok(hline_info)
}

fn d_cell_style(env_name: &str) -> Option<StyleStr> {
    if env_name.starts_with('d') {
        Some(StyleStr::Display)
    } else {
        Some(StyleStr::Text)
    }
}

fn append_to_cell(cell: &mut ParseNode, nodes: impl IntoIterator<Item = ParseNode>) {
    let inner = match cell {
        ParseNode::Styling { body, .. } => body.first_mut(),
        other => Some(other),
    };
    if let Some(ParseNode::OrdGroup { body, .. }) = inner {
        body.extend(nodes);
    }
}

pub fn parse_array(
    parser: &mut Parser,
    config: ArrayConfig,
    style: Option<StyleStr>,
) -> ParseResult<ParseNode> {
    parser.gullet.begin_group();

    if !config.single_row {
        parser.gullet.set_text_macro("\\cr", "\\\\\\relax");
    }

    let arraystretch = config.arraystretch.unwrap_or_else(|| {
        // Check if \arraystretch is defined as a macro (e.g., via \def\arraystretch{1.5})
        if let Some(def) = parser.gullet.get_macro("\\arraystretch") {
            let s = match def {
                MacroDefinition::Text(s) => s.clone(),
                MacroDefinition::Tokens { tokens, .. } => {
                    // Tokens are stored in reverse order (stack convention for expansion)
                    tokens
                        .iter()
                        .rev()
                        .map(|t| t.text.as_str())
                        .collect::<String>()
                }
                MacroDefinition::Function(_) => String::new(),
            };
            s.parse::<f64>().unwrap_or(1.0)
        } else {
            1.0
        }
    });

    parser.gullet.begin_group();

    let mut row: Vec<ParseNode> = Vec::new();
    let mut body: Vec<Vec<ParseNode>> = Vec::new();
    let mut row_tags: Vec<ArrayTag> = Vec::new();
    let mut row_gaps: Vec<Option<Measurement>> = Vec::new();
    let mut hlines_before_row: Vec<Vec<bool>> = Vec::new();
    let mut appending_to_last_cell = false;

    hlines_before_row.push(get_hlines(parser)?);

    loop {
        let break_token = if config.single_row { "\\end" } else { "\\\\" };
        let cell_body = parser.parse_expression(false, Some(break_token))?;
        parser.gullet.end_group();
        parser.gullet.begin_group();

        if appending_to_last_cell {
            if let Some(last_cell) = row.last_mut() {
                append_to_cell(last_cell, cell_body);
            }
        } else {
            let mut cell = ParseNode::OrdGroup {
                mode: parser.mode,
                body: cell_body,
                semisimple: None,
                loc: None,
            };

            if let Some(s) = style {
                cell = ParseNode::Styling {
                    mode: parser.mode,
                    style: s,
                    body: vec![cell],
                    loc: None,
                };
            }

            row.push(cell);
        }

        let next_tok = parser.fetch()?;
        let next = next_tok.text.clone();

        if next == "&" {
            if let Some(max) = config.max_num_cols {
                if row.len() >= max {
                    parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::msg("Too many tab characters: &"),
                        Some(&next_tok.loc),
                    )?;
                    parser.consume();
                    let amp_node = parser.error_literal("&", Some(next_tok.loc));
                    if let Some(last_cell) = row.last_mut() {
                        append_to_cell(last_cell, std::iter::once(amp_node));
                    }
                    appending_to_last_cell = true;
                    continue;
                }
            }
            parser.consume();
        } else if next == "\\end" || (parser.is_tolerant() && ends_array_body_tolerant(&next)) {
            // Arrays terminate newlines with `\crcr`, which consumes a trailing `\cr` only when
            // the last row consists of a single empty cell (matching KaTeX `array.ts`).
            let last_cell = row.last().unwrap();
            let is_empty_trailing = row.len() == 1
                && match (style, last_cell) {
                    (
                        Some(StyleStr::Text | StyleStr::Display),
                        ParseNode::Styling { body: sb, .. },
                    ) => {
                        matches!(sb.first(), Some(ParseNode::OrdGroup { body: ob, .. }) if ob.is_empty())
                    }
                    (None, ParseNode::OrdGroup { body: ob, .. }) => ob.is_empty(),
                    _ => false,
                };

            let row_tag =
                extract_trailing_tag_from_last_cell(parser, &mut row, config.auto_number)?;
            row_tags.push(row_tag);
            body.push(row);

            if is_empty_trailing && (body.len() > 1 || !config.empty_single_row) {
                body.pop();
                row_tags.pop();
            }

            if hlines_before_row.len() < body.len() + 1 {
                hlines_before_row.push(vec![]);
            }
            break;
        } else if next == "\\\\" {
            parser.consume();
            let size = if parser.gullet.future().text != " " {
                parser.parse_size_group(true)?
            } else {
                None
            };
            let gap = size.and_then(|s| {
                if let ParseNode::Size { value, .. } = s {
                    Some(value)
                } else {
                    None
                }
            });
            row_gaps.push(gap);

            let row_tag =
                extract_trailing_tag_from_last_cell(parser, &mut row, config.auto_number)?;
            row_tags.push(row_tag);
            body.push(row);
            hlines_before_row.push(get_hlines(parser)?);
            row = Vec::new();
            appending_to_last_cell = false;
        } else {
            return Err(ParseError::msg(format!(
                "Expected & or \\\\ or \\cr or \\end, got '{}'",
                next
            )));
        }
    }

    parser.gullet.end_group();
    parser.gullet.end_group();

    // Post-process row tags for auto-numbering
    let tags = if config.auto_number {
        let mut processed: Vec<ArrayTag> = Vec::with_capacity(row_tags.len());
        let mut any_visible = false;
        for raw_tag in &row_tags {
            match raw_tag {
                ArrayTag::Explicit(nodes) if !nodes.is_empty() => {
                    // Explicit \\tag{...}: step counter, keep tag content as-is
                    parser.equation_counter += 1;
                    processed.push(ArrayTag::Explicit(nodes.clone()));
                    any_visible = true;
                }
                ArrayTag::Explicit(_) => {
                    // Empty \\tag{}: treat as suppressed
                    processed.push(ArrayTag::Auto(false));
                }
                ArrayTag::Auto(true) => {
                    // Auto-number this row: step counter, generate "(N)", one node
                    // per character (a symbol node is laid out as a single glyph)
                    parser.equation_counter += 1;
                    let tag_nodes = format!("({})", parser.equation_counter)
                        .chars()
                        .map(|c| ParseNode::MathOrd {
                            mode: Mode::Math,
                            text: c.to_string(),
                            loc: None,
                        })
                        .collect();
                    processed.push(ArrayTag::Explicit(tag_nodes));
                    any_visible = true;
                }
                ArrayTag::Auto(false) => {
                    // Suppressed by \\nonumber or empty \\tag{}: no counter step, no tag
                    processed.push(ArrayTag::Auto(false));
                }
            }
        }
        if any_visible {
            Some(processed)
        } else {
            None
        }
    } else {
        // Not an auto-numbering environment: keep original behavior
        if row_tags
            .iter()
            .any(|t| matches!(t, ArrayTag::Explicit(nodes) if !nodes.is_empty()))
        {
            Some(row_tags)
        } else {
            None
        }
    };

    Ok(ParseNode::Array {
        mode: parser.mode,
        body,
        row_gaps,
        hlines_before_row,
        cols: config.cols,
        col_separation_type: config.col_separation_type,
        hskip_before_and_after: config.hskip_before_and_after,
        add_jot: config.add_jot,
        arraystretch,
        tags,
        leqno: config.leqno,
        is_cd: None,
        loc: None,
    })
}

fn parse_column_alignment(
    parser: &mut Parser,
    arg: &ParseNode,
    allowed_aligns: &[&str],
    allow_separators: bool,
    env_name: &str,
    max_cols: Option<usize>,
) -> ParseResult<Vec<AlignSpec>> {
    let colalign = match arg {
        ParseNode::OrdGroup { body, .. } => body.as_slice(),
        other if other.is_symbol_node() => std::slice::from_ref(other),
        _ => {
            parser.tolerate(
                RecoveryKind::TableStructure,
                ParseError::msg(format!("Invalid column alignment for {}", env_name)),
                None,
            )?;
            &[]
        }
    };

    let mut cols = Vec::new();
    let mut had_align_error = false;
    for nde in colalign {
        let Some(ca) = nde.symbol_text() else {
            parser.tolerate(
                RecoveryKind::TableStructure,
                ParseError::msg("Expected column alignment character"),
                None,
            )?;
            had_align_error = true;
            continue;
        };
        if allowed_aligns.contains(&ca) {
            cols.push(AlignSpec {
                align_type: AlignType::Align,
                align: Some(ca.to_string()),
                pregap: None,
                postgap: None,
            });
        } else if allow_separators && matches!(ca, "|" | ":") {
            cols.push(AlignSpec {
                align_type: AlignType::Separator,
                align: Some(ca.to_string()),
                pregap: None,
                postgap: None,
            });
        } else {
            parser.tolerate(
                RecoveryKind::TableStructure,
                ParseError::msg(format!("Unknown column alignment: {}", ca)),
                None,
            )?;
            had_align_error = true;
        }
    }

    if let Some(max) = max_cols {
        if cols.len() > max {
            let msg = if max == 1 {
                format!("{{{}}} can contain only one column", env_name)
            } else {
                format!("{{{}}} can contain at most {} columns", env_name, max)
            };
            parser.tolerate(RecoveryKind::TableStructure, ParseError::msg(msg), None)?;
            cols.truncate(max);
        }
    }

    if parser.is_tolerant()
        && !cols
            .iter()
            .any(|c| matches!(c.align_type, AlignType::Align))
    {
        if !had_align_error && cols.is_empty() {
            parser.record_diagnostic(
                RecoveryKind::TableStructure,
                format!("Empty column alignment in {}", env_name),
                None,
            );
        }
        cols.push(AlignSpec {
            align_type: AlignType::Align,
            align: Some("c".to_string()),
            pregap: None,
            postgap: None,
        });
    }

    Ok(cols)
}

// ── array / darray ───────────────────────────────────────────────────────

fn register_array(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_array(
        ctx: &mut EnvContext,
        args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let cols =
            parse_column_alignment(ctx.parser, &args[0], &["l", "c", "r"], true, "array", None)?;
        let max_num_cols = cols.len();
        let config = ArrayConfig {
            cols: Some(cols),
            hskip_before_and_after: Some(true),
            max_num_cols: Some(max_num_cols),
            ..Default::default()
        };
        parse_array(ctx.parser, config, d_cell_style(&ctx.env_name))
    }

    for name in &["array", "darray"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 1,
                num_optional_args: 0,
                handler: handle_array,
            },
        );
    }
}

// ── matrix variants ──────────────────────────────────────────────────────

fn register_matrix(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_matrix(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let base_name = ctx.env_name.replace('*', "");
        let delimiters: Option<(&str, &str)> = match base_name.as_str() {
            "matrix" => None,
            "pmatrix" => Some(("(", ")")),
            "bmatrix" => Some(("[", "]")),
            "Bmatrix" => Some(("\\{", "\\}")),
            "vmatrix" => Some(("|", "|")),
            "Vmatrix" => Some(("\\Vert", "\\Vert")),
            _ => None,
        };

        let mut col_align = "c".to_string();

        // mathtools starred matrix: parse optional [l|c|r] alignment
        if ctx.env_name.ends_with('*') {
            ctx.parser.gullet.consume_spaces();
            if ctx.parser.gullet.future().text == "[" {
                ctx.parser.gullet.pop_token();
                ctx.parser.gullet.consume_spaces();
                let align_tok = ctx.parser.gullet.pop_token();
                if !matches!(align_tok.text.as_str(), "l" | "c" | "r") {
                    ctx.parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::new("Expected l or c or r", Some(&align_tok)),
                        None,
                    )?;
                    if align_tok.text == "]" {
                        // Empty `[]` — closing `]` already consumed.
                    } else if ends_matrix_align_opt(&align_tok.text) {
                        ctx.parser.gullet.push_token(align_tok);
                    } else {
                        ctx.parser.gullet.consume_spaces();
                        if ctx.parser.gullet.future().text == "]" {
                            ctx.parser.gullet.pop_token();
                        }
                    }
                } else {
                    col_align = align_tok.text.clone();
                    ctx.parser.gullet.consume_spaces();
                    let close = ctx.parser.gullet.pop_token();
                    if close.text != "]" {
                        ctx.parser.tolerate(
                            RecoveryKind::TableStructure,
                            ParseError::new("Expected ]", Some(&close)),
                            None,
                        )?;
                        if ends_matrix_align_opt(&close.text) {
                            ctx.parser.gullet.push_token(close);
                        }
                    }
                }
            }
        }

        let config = ArrayConfig {
            hskip_before_and_after: Some(false),
            cols: Some(vec![AlignSpec {
                align_type: AlignType::Align,
                align: Some(col_align.clone()),
                pregap: None,
                postgap: None,
            }]),
            ..Default::default()
        };

        let mut res = parse_array(ctx.parser, config, d_cell_style(&ctx.env_name))?;

        // Fix cols to match actual number of columns
        if let ParseNode::Array {
            ref body,
            ref mut cols,
            ..
        } = res
        {
            let num_cols = body.iter().map(|r| r.len()).max().unwrap_or(0);
            *cols = Some(
                (0..num_cols)
                    .map(|_| AlignSpec {
                        align_type: AlignType::Align,
                        align: Some(col_align.to_string()),
                        pregap: None,
                        postgap: None,
                    })
                    .collect(),
            );
        }

        match delimiters {
            Some((left, right)) => Ok(ParseNode::LeftRight {
                mode: ctx.mode,
                body: vec![res],
                left: left.to_string(),
                right: right.to_string(),
                right_color: None,
                loc: None,
            }),
            None => Ok(res),
        }
    }

    for name in &[
        "matrix", "pmatrix", "bmatrix", "Bmatrix", "vmatrix", "Vmatrix", "matrix*", "pmatrix*",
        "bmatrix*", "Bmatrix*", "vmatrix*", "Vmatrix*",
    ] {
        map.insert(
            name,
            EnvSpec {
                num_args: 0,
                num_optional_args: 0,
                handler: handle_matrix,
            },
        );
    }
}

// ── cases / dcases / rcases / drcases ────────────────────────────────────

fn register_cases(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_cases(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let config = ArrayConfig {
            arraystretch: Some(1.2),
            cols: Some(vec![
                AlignSpec {
                    align_type: AlignType::Align,
                    align: Some("l".to_string()),
                    pregap: Some(0.0),
                    postgap: Some(1.0),
                },
                AlignSpec {
                    align_type: AlignType::Align,
                    align: Some("l".to_string()),
                    pregap: Some(0.0),
                    postgap: Some(0.0),
                },
            ]),
            ..Default::default()
        };

        let res = parse_array(ctx.parser, config, d_cell_style(&ctx.env_name))?;

        let (left, right) = if ctx.env_name.contains('r') {
            (".", "\\}")
        } else {
            ("\\{", ".")
        };

        Ok(ParseNode::LeftRight {
            mode: ctx.mode,
            body: vec![res],
            left: left.to_string(),
            right: right.to_string(),
            right_color: None,
            loc: None,
        })
    }

    for name in &["cases", "dcases", "rcases", "drcases"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 0,
                num_optional_args: 0,
                handler: handle_cases,
            },
        );
    }
}

// ── align / align* / aligned / split / alignat / alignat* / alignedat ────

fn handle_aligned(
    ctx: &mut EnvContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let is_split = ctx.env_name == "split";
    let is_alignat = ctx.env_name.contains("at");
    let sep_type = if is_alignat { "alignat" } else { "align" };
    let auto_number = !ctx.env_name.ends_with('*')
        && !is_split
        && ctx.env_name != "aligned"
        && ctx.env_name != "alignedat";

    let config = ArrayConfig {
        add_jot: Some(true),
        empty_single_row: true,
        col_separation_type: Some(sep_type.to_string()),
        max_num_cols: if is_split { Some(2) } else { None },
        auto_number,
        ..Default::default()
    };

    let mut res = parse_array(ctx.parser, config, Some(StyleStr::Display))?;

    // Extract explicit column count from first arg (alignat only)
    let mut num_maths = 0usize;
    let mut explicit_cols = 0usize;
    if let Some(ParseNode::OrdGroup { body, .. }) = args.first() {
        let mut arg_str = String::new();
        for node in body {
            if let Some(t) = node.symbol_text() {
                arg_str.push_str(t);
            }
        }
        if let Ok(n) = arg_str.parse::<usize>() {
            num_maths = n;
            explicit_cols = n * 2;
        }
    }
    let is_aligned = explicit_cols == 0;

    // Determine actual number of columns
    let mut num_cols = if let ParseNode::Array { ref body, .. } = res {
        body.iter().map(|r| r.len()).max().unwrap_or(0)
    } else {
        0
    };

    if let ParseNode::Array {
        body: ref mut array_body,
        ..
    } = res
    {
        for row in array_body.iter_mut() {
            // Prepend empty group at every even-indexed cell (2nd, 4th, ...)
            let mut i = 1;
            while i < row.len() {
                if let ParseNode::Styling {
                    body: ref mut styling_body,
                    ..
                } = row[i]
                {
                    if let Some(ParseNode::OrdGroup {
                        body: ref mut og_body,
                        ..
                    }) = styling_body.first_mut()
                    {
                        og_body.insert(
                            0,
                            ParseNode::OrdGroup {
                                mode: ctx.mode,
                                body: vec![],
                                semisimple: None,
                                loc: None,
                            },
                        );
                    }
                }
                i += 2;
            }

            if !is_aligned {
                let cur_maths = row.len() / 2;
                if num_maths < cur_maths {
                    ctx.parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::msg(format!(
                            "Too many math in a row: expected {}, but got {}",
                            num_maths, cur_maths
                        )),
                        None,
                    )?;
                    let drained: Vec<ParseNode> = row.drain(explicit_cols..).collect();
                    if let Some(last_allowed) = row.last_mut() {
                        for extra in drained {
                            let amp = ctx.parser.error_literal("&", None);
                            append_to_cell(last_allowed, std::iter::once(amp));
                            let extra_nodes = match extra {
                                ParseNode::Styling { body, .. } => body
                                    .into_iter()
                                    .flat_map(ParseNode::ord_argument)
                                    .collect::<Vec<_>>(),
                                other => ParseNode::ord_argument(other),
                            };
                            append_to_cell(last_allowed, extra_nodes);
                        }
                    }
                }
            } else if num_cols < row.len() {
                num_cols = row.len();
            }
        }
    }

    if !is_aligned {
        num_cols = explicit_cols;
    }

    let mut cols = Vec::new();
    for i in 0..num_cols {
        let (align, pregap) = if i % 2 == 1 {
            ("l", 0.0)
        } else if i > 0 && is_aligned {
            ("r", 1.0)
        } else {
            ("r", 0.0)
        };
        cols.push(AlignSpec {
            align_type: AlignType::Align,
            align: Some(align.to_string()),
            pregap: Some(pregap),
            postgap: Some(0.0),
        });
    }

    if let ParseNode::Array {
        cols: ref mut array_cols,
        col_separation_type: ref mut array_sep_type,
        ..
    } = res
    {
        *array_cols = Some(cols);
        *array_sep_type = Some(if is_aligned { "align" } else { "alignat" }.to_string());
    }

    Ok(res)
}

fn register_align(map: &mut HashMap<&'static str, EnvSpec>) {
    for name in &["align", "align*", "aligned", "split"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 0,
                num_optional_args: 0,
                handler: handle_aligned,
            },
        );
    }
}

// ── gathered / gather / gather* ──────────────────────────────────────────

fn register_gathered(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_gathered(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let auto_number = !ctx.env_name.ends_with('*') && ctx.env_name != "gathered";
        let config = ArrayConfig {
            cols: Some(vec![AlignSpec {
                align_type: AlignType::Align,
                align: Some("c".to_string()),
                pregap: None,
                postgap: None,
            }]),
            add_jot: Some(true),
            col_separation_type: Some("gather".to_string()),
            empty_single_row: true,
            auto_number,
            ..Default::default()
        };
        parse_array(ctx.parser, config, Some(StyleStr::Display))
    }

    for name in &["gathered", "gather", "gather*"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 0,
                num_optional_args: 0,
                handler: handle_gathered,
            },
        );
    }
}

// ── equation / equation* ─────────────────────────────────────────────────

fn register_equation(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_equation(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let auto_number = !ctx.env_name.ends_with('*');
        let config = ArrayConfig {
            empty_single_row: true,
            single_row: true,
            max_num_cols: Some(1),
            auto_number,
            ..Default::default()
        };
        parse_array(ctx.parser, config, Some(StyleStr::Display))
    }

    for name in &["equation", "equation*"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 0,
                num_optional_args: 0,
                handler: handle_equation,
            },
        );
    }
}

// ── smallmatrix ──────────────────────────────────────────────────────────

fn register_smallmatrix(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_smallmatrix(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let config = ArrayConfig {
            arraystretch: Some(0.5),
            ..Default::default()
        };
        let mut res = parse_array(ctx.parser, config, Some(StyleStr::Script))?;
        if let ParseNode::Array {
            ref mut col_separation_type,
            ..
        } = res
        {
            *col_separation_type = Some("small".to_string());
        }
        Ok(res)
    }

    map.insert(
        "smallmatrix",
        EnvSpec {
            num_args: 0,
            num_optional_args: 0,
            handler: handle_smallmatrix,
        },
    );
}

// ── alignat / alignat* / alignedat ──────────────────────────────────────

fn register_alignat(map: &mut HashMap<&'static str, EnvSpec>) {
    for name in &["alignat", "alignat*", "alignedat"] {
        map.insert(
            name,
            EnvSpec {
                num_args: 1,
                num_optional_args: 0,
                handler: handle_aligned,
            },
        );
    }
}

// ── CD (amscd commutative diagrams) ──────────────────────────────────────

fn register_cd(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_cd(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        // Collect all raw tokens until \end
        let mut raw: Vec<Token> = Vec::new();
        loop {
            let tok = ctx.parser.gullet.future().clone();
            if tok.text == "\\end" || tok.text == "EOF" {
                break;
            }
            ctx.parser.gullet.pop_token();
            raw.push(tok);
        }

        // Split into rows at \\ or \cr
        let rows = cd_split_rows(raw);

        let mut body: Vec<Vec<ParseNode>> = Vec::new();
        let mut row_gaps: Vec<Option<Measurement>> = Vec::new();
        let mut hlines_before_row: Vec<Vec<bool>> = Vec::new();
        hlines_before_row.push(vec![]);

        for row_toks in rows {
            // Skip purely-whitespace rows
            if row_toks.iter().all(|t| t.text == " ") {
                continue;
            }
            let cells = cd_parse_row(ctx.parser, row_toks)?;
            if !cells.is_empty() {
                body.push(cells);
                row_gaps.push(None);
                hlines_before_row.push(vec![]);
            }
        }

        if body.is_empty() {
            body.push(vec![]);
            hlines_before_row.push(vec![]);
        }

        Ok(ParseNode::Array {
            mode: ctx.mode,
            body,
            row_gaps,
            hlines_before_row,
            cols: None,
            col_separation_type: Some("CD".to_string()),
            hskip_before_and_after: Some(false),
            add_jot: None,
            arraystretch: 1.0,
            tags: None,
            leqno: None,
            is_cd: Some(true),
            loc: None,
        })
    }

    map.insert(
        "CD",
        EnvSpec {
            num_args: 0,
            num_optional_args: 0,
            handler: handle_cd,
        },
    );
}

/// Split a flat token list into rows at `\\` or `\cr` boundaries.
fn cd_split_rows(tokens: Vec<Token>) -> Vec<Vec<Token>> {
    let mut rows: Vec<Vec<Token>> = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    for tok in tokens {
        if tok.text == "\\\\" || tok.text == "\\cr" {
            rows.push(current);
            current = Vec::new();
        } else {
            current.push(tok);
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    rows
}

/// Collect tokens from `tokens[start..]` up to (but not including) the first
/// token whose text equals `delimiter`.  Returns (collected_tokens, tokens_consumed).
/// `tokens_consumed` includes the delimiter itself if found.
fn cd_collect_until(tokens: &[Token], start: usize, delimiter: &str) -> (Vec<Token>, usize) {
    let mut result = Vec::new();
    let mut i = start;
    while i < tokens.len() {
        if tokens[i].text == delimiter {
            i += 1; // consume the delimiter
            break;
        }
        result.push(tokens[i].clone());
        i += 1;
    }
    (result, i - start)
}

/// Collect tokens from `tokens[start..]` up to (but not including) the next `@`.
fn cd_collect_until_at(tokens: &[Token], start: usize) -> (Vec<Token>, usize) {
    let mut result = Vec::new();
    let mut i = start;
    while i < tokens.len() && tokens[i].text != "@" {
        result.push(tokens[i].clone());
        i += 1;
    }
    (result, i - start)
}

/// Use the parser to parse a token slice as a math OrdGroup.
/// Tokens must be in forward order; this function reverses them internally for subparse().
fn cd_parse_tokens(parser: &mut Parser, tokens: Vec<Token>) -> ParseResult<ParseNode> {
    // Filter pure whitespace
    let has_content = tokens.iter().any(|t| t.text != " ");
    if !has_content {
        return Ok(ParseNode::OrdGroup {
            mode: parser.mode,
            body: vec![],
            semisimple: None,
            loc: None,
        });
    }
    // subparse() expects tokens in reverse order (stack convention)
    let mut rev = tokens;
    rev.reverse();
    let body = parser.subparse(rev)?;
    Ok(ParseNode::OrdGroup {
        mode: parser.mode,
        body,
        semisimple: None,
        loc: None,
    })
}

/// Parse one row of a CD environment from its raw token list.
/// Returns the list of ParseNode cells for the grid row.
fn cd_parse_row(parser: &mut Parser, row_tokens: Vec<Token>) -> ParseResult<Vec<ParseNode>> {
    let toks = &row_tokens;
    let n = toks.len();
    let mut cells: Vec<ParseNode> = Vec::new();
    let mut i = 0usize;

    while i < n {
        // Skip spaces at start of each cell
        while i < n && toks[i].text == " " {
            i += 1;
        }
        if i >= n {
            break;
        }

        if toks[i].text == "@" {
            let at_loc = toks[i].loc.clone();
            i += 1; // consume `@`
            if i >= n {
                parser.tolerate(
                    RecoveryKind::TableStructure,
                    ParseError::msg("Unexpected end of CD row after @"),
                    Some(&at_loc),
                )?;
                let err_node = parser.error_literal("@", Some(at_loc));
                cells.push(ParseNode::OrdGroup {
                    mode: parser.mode,
                    body: vec![err_node],
                    semisimple: None,
                    loc: None,
                });
                break;
            }
            let dir = toks[i].text.clone();
            let dir_loc = toks[i].loc.clone();
            i += 1; // consume direction char

            let mode = parser.mode;
            let arrow = match dir.as_str() {
                ">" | "<" => {
                    let (above_toks, c1) = cd_collect_until(toks, i, &dir);
                    i += c1;
                    let (below_toks, c2) = cd_collect_until(toks, i, &dir);
                    i += c2;
                    let label_above = cd_parse_tokens(parser, above_toks)?;
                    let label_below = cd_parse_tokens(parser, below_toks)?;
                    ParseNode::CdArrow {
                        mode,
                        direction: if dir == ">" { "right" } else { "left" }.to_string(),
                        label_above: Some(Box::new(label_above)),
                        label_below: Some(Box::new(label_below)),
                        loc: None,
                    }
                }
                "V" | "A" => {
                    let (left_toks, c1) = cd_collect_until(toks, i, &dir);
                    i += c1;
                    let (right_toks, c2) = cd_collect_until(toks, i, &dir);
                    i += c2;
                    let label_above = cd_parse_tokens(parser, left_toks)?;
                    let label_below = cd_parse_tokens(parser, right_toks)?;
                    ParseNode::CdArrow {
                        mode,
                        direction: if dir == "V" { "down" } else { "up" }.to_string(),
                        label_above: Some(Box::new(label_above)),
                        label_below: Some(Box::new(label_below)),
                        loc: None,
                    }
                }
                "=" => ParseNode::CdArrow {
                    mode,
                    direction: "horiz_eq".to_string(),
                    label_above: None,
                    label_below: None,
                    loc: None,
                },
                "|" => ParseNode::CdArrow {
                    mode,
                    direction: "vert_eq".to_string(),
                    label_above: None,
                    label_below: None,
                    loc: None,
                },
                "." => ParseNode::CdArrow {
                    mode,
                    direction: "none".to_string(),
                    label_above: None,
                    label_below: None,
                    loc: None,
                },
                _ => {
                    parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::msg(format!("Unknown CD directive: @{}", dir)),
                        Some(&dir_loc),
                    )?;
                    ParseNode::OrdGroup {
                        mode,
                        body: vec![parser.error_literal(&format!("@{}", dir), Some(dir_loc))],
                        semisimple: None,
                        loc: None,
                    }
                }
            };
            cells.push(arrow);
        } else {
            // Object cell: collect until next `@`
            let (obj_toks, consumed) = cd_collect_until_at(toks, i);
            i += consumed;
            let obj = cd_parse_tokens(parser, obj_toks)?;
            cells.push(obj);
        }
    }

    // Post-process: structure cells into the (2n-1) grid pattern.
    Ok(cd_structure_row(cells, parser.mode))
}

/// Given the raw parsed cells of one CD row, produce the correctly-structured grid row.
///
/// Object rows already alternate: obj, h-arrow, obj, h-arrow, …, obj.
/// Arrow rows contain only CdArrow nodes (plus whitespace OrdGroups which we strip),
/// and need empty OrdGroup fillers inserted between consecutive arrows.
fn cd_structure_row(cells: Vec<ParseNode>, mode: Mode) -> Vec<ParseNode> {
    // Detect arrow row: all cells are either CdArrow or empty OrdGroup
    let is_arrow_row = cells.iter().all(|c| match c {
        ParseNode::CdArrow { .. } => true,
        ParseNode::OrdGroup { body, .. } => body.is_empty(),
        _ => false,
    }) && cells.iter().any(|c| matches!(c, ParseNode::CdArrow { .. }));

    if is_arrow_row {
        let arrows: Vec<ParseNode> = cells
            .into_iter()
            .filter(|c| matches!(c, ParseNode::CdArrow { .. }))
            .collect();

        if arrows.is_empty() {
            return vec![];
        }

        let empty = || ParseNode::OrdGroup {
            mode,
            body: vec![],
            semisimple: None,
            loc: None,
        };

        let mut result = Vec::with_capacity(arrows.len() * 2 - 1);
        for (idx, arrow) in arrows.into_iter().enumerate() {
            if idx > 0 {
                result.push(empty());
            }
            result.push(arrow);
        }
        result
    } else {
        // Object row: already in correct format
        cells
    }
}

// ── subarray ────────────────────────────────────────────────────────────

fn register_subarray(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_subarray(
        ctx: &mut EnvContext,
        args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        let cols = parse_column_alignment(
            ctx.parser,
            &args[0],
            &["l", "c"],
            false,
            "subarray",
            Some(1),
        )?;

        let config = ArrayConfig {
            cols: Some(cols),
            hskip_before_and_after: Some(false),
            arraystretch: Some(0.5),
            max_num_cols: if ctx.parser.is_tolerant() {
                Some(1)
            } else {
                None
            },
            ..Default::default()
        };

        let res = parse_array(ctx.parser, config, Some(StyleStr::Script))?;

        if let ParseNode::Array { ref body, .. } = res {
            if !body.is_empty() && body[0].len() > 1 {
                return Err(ParseError::msg("{subarray} can contain only one column"));
            }
        }

        Ok(res)
    }

    map.insert(
        "subarray",
        EnvSpec {
            num_args: 1,
            num_optional_args: 0,
            handler: handle_subarray,
        },
    );
}

// ── prooftree (bussproofs subset) ───────────────────────────────────────
//
// Implemented: \AxiomC, \UnaryInfC, \BinaryInfC, \TrinaryInfC, \QuaternaryInfC,
//   \QuinaryInfC (and their abbreviations \AXC, \UIC, \BIC, \TIC),
//   \LeftLabel/\RightLabel (and \LL, \RL), \fCenter,
//   line styles: \solidLine, \dashedLine, \noLine (and \always* variants),
//   \rootAtTop, \rootAtBottom (and \always* variants).
//
// Not yet implemented: \InsertBetweenHyps, \ScoreTree, \Cell, \noCell.

fn register_prooftree(map: &mut HashMap<&'static str, EnvSpec>) {
    fn handle_prooftree(
        ctx: &mut EnvContext,
        _args: Vec<ParseNode>,
        _opt_args: Vec<Option<ParseNode>>,
    ) -> ParseResult<ParseNode> {
        parse_prooftree(ctx.parser)
    }

    map.insert(
        "prooftree",
        EnvSpec {
            num_args: 0,
            num_optional_args: 0,
            handler: handle_prooftree,
        },
    );
}

fn proof_command_arity(name: &str) -> Option<usize> {
    match name {
        "\\UnaryInfC" | "\\UnaryInf" | "\\UIC" => Some(1),
        "\\BinaryInfC" | "\\BinaryInf" | "\\BIC" => Some(2),
        "\\TrinaryInfC" | "\\TrinaryInf" | "\\TIC" => Some(3),
        "\\QuaternaryInfC" | "\\QuaternaryInf" => Some(4),
        "\\QuinaryInfC" | "\\QuinaryInf" => Some(5),
        _ => None,
    }
}

fn parse_prooftree_arg(parser: &mut Parser, command: &str) -> ParseResult<Vec<ParseNode>> {
    match parser.parse_argument_group(false, None)? {
        Some(arg) => Ok(ParseNode::ord_argument(arg)),
        None => {
            parser.tolerate(
                RecoveryKind::MissingArgument,
                ParseError::msg(format!("Expected argument for {}", command)),
                None,
            )?;
            Ok(vec![parser.placeholder_with_reserve(None, 1)])
        }
    }
}

fn push_placeholder_proof_branch(
    parser: &Parser,
    stack: &mut Vec<(ProofBranch, usize)>,
    premises_with_depth: Vec<(ProofBranch, usize)>,
    loc: Option<SourceLocation>,
) -> ParseResult<()> {
    let placeholder = vec![parser.placeholder_with_reserve(loc, 1)];
    let premise_depth = premises_with_depth
        .iter()
        .map(|(_, d)| *d)
        .max()
        .unwrap_or(0);
    let depth = 1 + parse_nodes_logical_depth(&placeholder).max(premise_depth);
    parser
        .depth_budget()
        .ensure_additional(depth)
        .map_err(|_| ParseError::recursion_limit_exceeded())?;
    let premises = premises_with_depth
        .into_iter()
        .map(|(branch, _)| branch)
        .collect();
    stack.push((
        ProofBranch {
            conclusion: placeholder,
            premises,
            left_label: None,
            right_label: None,
            line_style: ProofLineStyle::None,
            root_at_top: false,
        },
        depth,
    ));
    Ok(())
}

fn parse_prooftree(parser: &mut Parser) -> ParseResult<ParseNode> {
    // Track structural depth alongside each branch.  A prooftree is assembled
    // iteratively, so expression recursion alone cannot protect this tree shape.
    let mut stack: Vec<(ProofBranch, usize)> = Vec::new();
    let mut left_label: Option<Vec<ParseNode>> = None;
    let mut right_label: Option<Vec<ParseNode>> = None;
    let mut next_line_style = ProofLineStyle::Solid;
    let mut default_line_style = ProofLineStyle::Solid;
    let mut next_root_at_top = false;
    let mut default_root_at_top = false;

    loop {
        parser.consume_spaces()?;
        let token = parser.fetch()?;
        let command = token.text.clone();

        if command == "\\end" || (parser.is_tolerant() && ends_prooftree_tolerant(&command)) {
            break;
        }
        parser.consume();

        match command.as_str() {
            "\\AxiomC" | "\\Axiom" | "\\AXC" => {
                let conclusion = parse_prooftree_arg(parser, &command)?;
                let depth = 1 + parse_nodes_logical_depth(&conclusion);
                parser
                    .depth_budget()
                    .ensure_additional(depth)
                    .map_err(|_| ParseError::recursion_limit_exceeded())?;
                stack.push((
                    ProofBranch {
                        conclusion,
                        premises: Vec::new(),
                        left_label: None,
                        right_label: None,
                        line_style: ProofLineStyle::None,
                        root_at_top: false,
                    },
                    depth,
                ));
            }
            "\\LeftLabel" | "\\LL" => {
                left_label = Some(parse_prooftree_arg(parser, &command)?);
            }
            "\\RightLabel" | "\\RL" => {
                right_label = Some(parse_prooftree_arg(parser, &command)?);
            }
            "\\singleLine" | "\\solidLine" => {
                next_line_style = ProofLineStyle::Solid;
            }
            "\\dashedLine" => {
                next_line_style = ProofLineStyle::Dashed;
            }
            "\\noLine" => {
                next_line_style = ProofLineStyle::None;
            }
            "\\alwaysSingleLine" | "\\alwaysSolidLine" => {
                default_line_style = ProofLineStyle::Solid;
                next_line_style = ProofLineStyle::Solid;
            }
            "\\alwaysDashedLine" => {
                default_line_style = ProofLineStyle::Dashed;
                next_line_style = ProofLineStyle::Dashed;
            }
            "\\alwaysNoLine" => {
                default_line_style = ProofLineStyle::None;
                next_line_style = ProofLineStyle::None;
            }
            "\\rootAtTop" => {
                next_root_at_top = true;
            }
            "\\rootAtBottom" => {
                next_root_at_top = false;
            }
            "\\alwaysRootAtTop" => {
                default_root_at_top = true;
                next_root_at_top = true;
            }
            "\\alwaysRootAtBottom" => {
                default_root_at_top = false;
                next_root_at_top = false;
            }
            name if proof_command_arity(name).is_some() => {
                let arity = proof_command_arity(name).unwrap();
                if stack.len() < arity {
                    parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::msg(format!(
                            "{} needs {} premise(s), but only {} available",
                            name,
                            arity,
                            stack.len()
                        )),
                        Some(&token.loc),
                    )?;
                    let missing = arity - stack.len();
                    for _ in 0..missing {
                        push_placeholder_proof_branch(
                            parser,
                            &mut stack,
                            Vec::new(),
                            Some(token.loc.clone()),
                        )?;
                    }
                }
                let conclusion = parse_prooftree_arg(parser, name)?;
                let start = stack.len() - arity;
                let premise_entries = stack.split_off(start);
                let payload_depth = parse_nodes_logical_depth(&conclusion)
                    .max(
                        left_label
                            .as_deref()
                            .map(parse_nodes_logical_depth)
                            .unwrap_or(0),
                    )
                    .max(
                        right_label
                            .as_deref()
                            .map(parse_nodes_logical_depth)
                            .unwrap_or(0),
                    );
                let premise_depth = premise_entries
                    .iter()
                    .map(|(_, depth)| *depth)
                    .max()
                    .unwrap_or(0);
                let depth = 1 + payload_depth.max(premise_depth);
                parser
                    .depth_budget()
                    .ensure_additional(depth)
                    .map_err(|_| ParseError::recursion_limit_exceeded())?;
                let premises = premise_entries
                    .into_iter()
                    .map(|(branch, _)| branch)
                    .collect();
                stack.push((
                    ProofBranch {
                        conclusion,
                        premises,
                        left_label: left_label.take(),
                        right_label: right_label.take(),
                        line_style: next_line_style.clone(),
                        root_at_top: next_root_at_top,
                    },
                    depth,
                ));
                next_line_style = default_line_style.clone();
                next_root_at_top = default_root_at_top;
            }
            _ => {
                parser.tolerate(
                    RecoveryKind::MisplacedModifier,
                    ParseError::msg(format!(
                        "{} valid only as a supported bussproofs command within prooftree",
                        command
                    )),
                    Some(&token.loc),
                )?;
                continue;
            }
        }
    }

    if stack.len() != 1 {
        parser.tolerate(
            RecoveryKind::TableStructure,
            ParseError::msg(format!(
                "prooftree ended with {} proof stack item(s), expected 1",
                stack.len()
            )),
            None,
        )?;
        let existing = std::mem::take(&mut stack);
        push_placeholder_proof_branch(parser, &mut stack, existing, None)?;
    }

    if left_label.is_some() || right_label.is_some() {
        parser.tolerate(
            RecoveryKind::MisplacedModifier,
            ParseError::msg(
                "prooftree has a \\LeftLabel or \\RightLabel without a following inference command",
            ),
            None,
        )?;
    }

    Ok(ParseNode::ProofTree {
        mode: parser.mode,
        tree: stack.pop().unwrap().0,
        loc: None,
    })
}
